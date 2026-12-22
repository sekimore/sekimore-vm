package main

// folders: two-way sync of one VM folder with a normal host folder (Issue #14, the Windows host
// side). The VM runs the UNCHANGED agent of the macOS kit, spike/vz-wiring/guest/sync/sync.py
// ("sync.py agent --vsock PORT --base B --trash T"); this is the host's half of folders.py, in Go,
// because folders.py needs dir_fd, O_NOFOLLOW, fcntl and select on pipes, and CPython on Windows has
// no AF_UNIX (and Python may be absent).
//
// Wire (sync.py PROTO 2): frames of a 4-byte big-endian length + a JSON object; a frame with "size"
// is followed by exactly that many raw bytes. Ops: hello, scan, get, puts, delete, mkdir, rmdir, wait.
//
// One round: scan both sides (the VM's scan runs while the host's does), decide each path against
// the base (the last synced key per path: (type, sha256, exec), never mtimes), apply, save the base.
// Between rounds the agent's "wait" (inotify in the VM) and a host rescan (polling, with a
// size+mtime -> sha256 cache).
//
// The rules are folders.py's two-way rules: a change on one side goes to the other; both changed ->
// the VM wins, the host's version is renamed to <stem>.sync-conflict-<stamp>-host<ext> first (and
// then syncs up as a new file); deleted on one side and edited on the other -> the edit is kept.
// Host files replaced or deleted go to <state>/history/<stamp>/<path>, never unlinked. A change is
// acted on once it looked the same in two rounds in a row, or is older than -quiet (a writer is done
// with it); a deletion always waits one round.
//
// Not ported from folders.py: the pause and approve on a mass delete or rewrite; the vm-to-host and
// host-to-vm directions; the git-aware mode (options.git); nested folder pairs; the read-only host
// copy; the lock shared by several host processes on one folder; the "unacked" bookkeeping of a
// write whose answer the link lost (here such a write shows up as equal on both sides next round
// and is recorded then).
//
// Windows specifics: NTFS has no exec bit, so host mode bits are ignored on every OS (the Linux tests
// then exercise the same rule); a host file's exec bit is the base's when its sha256 matches the
// base, else false. Links, junctions and other reparse points on the host are never followed: they
// are reported and their path left alone on both sides.

import (
	"bufio"
	"bytes"
	"crypto/sha256"
	"encoding/binary"
	"encoding/hex"
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"io"
	"log"
	"net"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"time"
	"unicode"
	"unicode/utf8"
)

const (
	syncProto     = 2
	syncTmpPrefix = ".sekimore-sync-"
	syncMaxFrame  = 64 << 20
	syncMinRate   = 1 << 20 // bytes/s a frame or stream must at least arrive at (as sync.py's Conn)
	batchFiles    = 128
	batchBytes    = 64 << 20
)

var defaultExclude = []string{".git", "node_modules", ".DS_Store"}

// ---- names (sync.py name_problem, path_problem, fold, collisions) ---------------------------------

const winBad = `<>:"\|?*`

var winReserved = func() map[string]bool {
	m := map[string]bool{"CON": true, "PRN": true, "AUX": true, "NUL": true}
	for i := 1; i <= 9; i++ {
		m[fmt.Sprintf("COM%d", i)], m[fmt.Sprintf("LPT%d", i)] = true, true
	}
	return m
}()

// nameProblem says why a path component cannot land on a Windows (or macOS) host, or "".
func nameProblem(name string) string {
	if name == "" || name == "." || name == ".." || strings.ContainsAny(name, "/\x00") {
		return "invalid-name"
	}
	// Python sends a name that is not UTF-8 with lone surrogates, which Go's decoder turns into U+FFFD
	if !utf8.ValidString(name) || strings.ContainsRune(name, utf8.RuneError) {
		return "not-utf8"
	}
	if len(name) > 255 {
		return "name-too-long"
	}
	for _, r := range name {
		if r < 32 || r == 127 {
			return "control-char"
		}
	}
	stem, _, _ := strings.Cut(name, ".")
	if strings.ContainsAny(name, winBad) || strings.HasSuffix(name, ".") || strings.HasSuffix(name, " ") ||
		winReserved[strings.ToUpper(strings.TrimRight(stem, " "))] {
		return "windows-name"
	}
	return ""
}

func pathProblem(p string) string {
	if p == "" || strings.HasPrefix(p, "/") {
		return "invalid-path"
	}
	if len(p) > 1000 {
		return "path-too-long"
	}
	for _, c := range strings.Split(p, "/") {
		if why := nameProblem(c); why != "" {
			return why
		}
	}
	return ""
}

// fold is the key under which Windows sees two names as one file. sync.py folds for macOS too
// (casefold + NFC, ignorable code points dropped); Go's standard library has neither casefold nor
// NFC. NTFS compares names through its upcase table (a simple per-character uppercase) and does NOT
// normalize Unicode, so per-rune unicode.ToUpper is the closer model for this host: "é" (NFC) and
// "é" (NFD) are two files on NTFS and are not reported (sync.py's "collision-unicode" never
// appears here). Limitation: Go's tables may differ from a given volume's upcase table in rare
// characters.
func fold(name string) string { return strings.Map(unicode.ToUpper, name) }

// collisions: {path: "collision-case"} for every path whose folded spelling another path shares.
func collisions(paths []string) map[string]string {
	groups := map[string][]string{}
	for _, p := range paths {
		c := strings.Split(p, "/")
		for i := range c {
			c[i] = fold(c[i])
		}
		k := strings.Join(c, "/")
		groups[k] = append(groups[k], p)
	}
	out := map[string]string{}
	for _, g := range groups {
		if len(g) > 1 {
			for _, p := range g {
				out[p] = "collision-case"
			}
		}
	}
	return out
}

// ignorable: code points HFS+ ignores in names (sync.py IGNORABLE). Dropped before comparing with
// the excluded names only, so a host name the agent sees as ".git" (".g\u200cit") is never put.
func ignorable(r rune) bool {
	return r >= 0x200B && r <= 0x200F || r >= 0x202A && r <= 0x202E || r >= 0x2060 && r <= 0x2064 ||
		r >= 0x206A && r <= 0x206F || r == 0xFEFF
}

func excludedName(name string, names []string) bool {
	f := fold(strings.Map(func(r rune) rune {
		if ignorable(r) {
			return -1
		}
		return r
	}, name))
	for _, n := range names {
		if f == fold(n) {
			return true
		}
	}
	return strings.HasPrefix(f, fold(syncTmpPrefix)) || strings.HasPrefix(f, "._")
}

// ---- keys and the decision table ------------------------------------------------------------------

// key is what two sides compare (sync.py key_of); a nil *key is "absent".
type key struct {
	T   string // f, d (l, o, u never get this far: refused)
	Sha string
	X   bool
}

func (k key) MarshalJSON() ([]byte, error) {
	var sha any
	if k.Sha != "" {
		sha = k.Sha
	}
	return json.Marshal([]any{k.T, sha, k.X})
}

func (k *key) UnmarshalJSON(b []byte) error {
	var a []json.RawMessage
	var sha *string
	if err := json.Unmarshal(b, &a); err != nil || len(a) != 3 {
		return fmt.Errorf("key %s: want [type, sha, exec]", b)
	}
	if json.Unmarshal(a[0], &k.T) != nil || json.Unmarshal(a[1], &sha) != nil || json.Unmarshal(a[2], &k.X) != nil {
		return fmt.Errorf("key %s: bad field", b)
	}
	k.Sha = ""
	if sha != nil {
		k.Sha = *sha
	}
	return nil
}

func keyEq(a, b *key) bool { return (a == nil) == (b == nil) && (a == nil || *a == *b) }

type act int

const (
	actNone act = iota
	actRecord
	actToHost
	actToVM
	actConflict
	actTypeConflict
)

// decide is folders.py's two-way table for one path: v and h the two sides' keys, b the base.
// Two files with the same content count as the same whatever their exec bits (the host has none):
// the VM's key is recorded, so a first sync of identical content or a chmod in the VM is no transfer.
func decide(v, h, b *key) act {
	if keyEq(v, h) || v != nil && h != nil && v.T == "f" && h.T == "f" && v.Sha == h.Sha {
		if !keyEq(v, b) {
			return actRecord
		}
		return actNone
	}
	vc, hc := !keyEq(v, b), !keyEq(h, b)
	switch {
	case vc && !hc:
		return actToHost
	case hc && !vc:
		return actToVM
	case v == nil:
		return actToVM // deleted in the VM, changed on the host: keep the edit
	case h == nil:
		return actToHost
	case v.T == "f" && h.T == "f":
		return actConflict
	}
	return actTypeConflict
}

// hostKey: NTFS has no exec bit. A host file's is the base's when its content is the base's
// (a touch or a rewrite of the same bytes never clears the VM's), else false.
func hostKey(r *hostRec, b *key) *key {
	if r == nil {
		return nil
	}
	if r.T == "d" {
		return &key{T: "d"}
	}
	return &key{T: "f", Sha: r.Sha, X: b != nil && b.T == "f" && b.Sha == r.Sha && b.X}
}

// ---- the wire ------------------------------------------------------------------------------------

// linkErr: the link failed (timed out, closed, broke the protocol): the round ends, we reconnect.
type linkErr struct{ err error }

func (e linkErr) Error() string { return "link: " + e.err.Error() }
func (e linkErr) Unwrap() error { return e.err }

var errChanged = errors.New("changed since the scan (retry next round)")

func appendSyncFrame(dst []byte, obj any) ([]byte, error) {
	b, err := json.Marshal(obj)
	if err != nil {
		return nil, err
	}
	if len(b) > syncMaxFrame {
		return nil, fmt.Errorf("frame of %d bytes", len(b))
	}
	dst = binary.BigEndian.AppendUint32(dst, uint32(len(b)))
	return append(dst, b...), nil
}

// readSyncFrame reads one frame's JSON object (its raw bytes).
func readSyncFrame(r io.Reader) ([]byte, error) {
	var h [4]byte
	if _, err := io.ReadFull(r, h[:]); err != nil {
		return nil, err
	}
	n := binary.BigEndian.Uint32(h[:])
	if n > syncMaxFrame {
		return nil, fmt.Errorf("frame of %d bytes", n)
	}
	b := make([]byte, n)
	if _, err := io.ReadFull(r, b); err != nil {
		return nil, err
	}
	if t := bytes.TrimLeft(b, " \t\r\n"); len(t) == 0 || t[0] != '{' {
		return nil, errors.New("frame is not an object")
	}
	return b, nil
}

type deadliner interface {
	SetReadDeadline(time.Time) error
	SetWriteDeadline(time.Time) error
}

type syncConn struct {
	c   io.Closer
	r   *bufio.Reader
	w   io.Writer
	dl  deadliner // nil: no deadlines (a test pipe)
	tmo time.Duration
}

func (s *syncConn) limit(n int64, extra time.Duration) time.Time {
	return time.Now().Add(s.tmo + extra + time.Duration(n)*time.Second/syncMinRate)
}

// send writes a frame, then size bytes from body (which must write exactly that many).
func (s *syncConn) send(obj any, body func(io.Writer) error, size int64) error {
	b, err := appendSyncFrame(nil, obj)
	if err != nil {
		return err
	}
	if s.dl != nil {
		s.dl.SetWriteDeadline(s.limit(int64(len(b))+size, 0))
	}
	bw := bufio.NewWriterSize(s.w, 1<<20)
	if _, err := bw.Write(b); err != nil {
		return linkErr{err}
	}
	if body != nil {
		if err := body(bw); err != nil {
			return linkErr{err}
		}
	}
	if err := bw.Flush(); err != nil {
		return linkErr{err}
	}
	return nil
}

// recv reads one frame into v, waiting at most the I/O timeout plus extra.
func (s *syncConn) recv(v any, extra time.Duration) error {
	if s.dl != nil {
		s.dl.SetReadDeadline(s.limit(0, extra))
	}
	b, err := readSyncFrame(s.r)
	if err != nil {
		return linkErr{err}
	}
	if err := json.Unmarshal(b, v); err != nil {
		return linkErr{fmt.Errorf("bad frame: %v", err)}
	}
	return nil
}

// stream gives the next n raw bytes; its read errors are link errors.
func (s *syncConn) stream(n int64) *io.LimitedReader {
	if s.dl != nil {
		s.dl.SetReadDeadline(s.limit(n, 0))
	}
	return &io.LimitedReader{R: linkReader{s.r}, N: n}
}

type linkReader struct{ r io.Reader }

func (l linkReader) Read(p []byte) (int, error) {
	n, err := l.r.Read(p)
	if err != nil && err != io.EOF {
		err = linkErr{err}
	} else if err == io.EOF {
		err = linkErr{io.ErrUnexpectedEOF}
	}
	return n, err
}

func drain(r *io.LimitedReader) error {
	_, err := io.Copy(io.Discard, r)
	return err
}

// ---- the folder ----------------------------------------------------------------------------------

type vmRec struct {
	T     string
	Size  int64
	X     bool
	Sha   string // "" with T f: it was changing during the scan
	Ctime int64
}

type hostRec struct {
	T     string // f, d, l (a link or junction), o (other), u (unreadable)
	Size  int64
	Mtime int64
	Sha   string // "" with T f: it was changing
}

type refusal struct {
	Path string `json:"path"`
	Why  string `json:"why"`
}

type folderStats struct {
	Rounds      int64     `json:"rounds"`
	LastRoundMs int64     `json:"last_round_ms"`
	UpFiles     int64     `json:"up_files"`
	UpBytes     int64     `json:"up_bytes"`
	DownFiles   int64     `json:"down_files"`
	DownBytes   int64     `json:"down_bytes"`
	Deletes     int64     `json:"deletes"`
	Conflicts   int64     `json:"conflicts"`
	Refused     []refusal `json:"refused"`
	Errors      int64     `json:"errors"`
	LastError   string    `json:"last_error,omitempty"`
	Pending     int       `json:"pending"`
	Connected   bool      `json:"connected"`
}

type foldersCfg struct {
	dial      func() (*syncConn, error)
	root      string // the VM folder (absolute, under the agent's --base)
	host      string
	state     string
	statsFile string
	names     []string
	wait      time.Duration
	quiet     time.Duration
	once      bool
	logf      func(string, ...any)
}

type folders struct {
	foldersCfg
	conn      *syncConn
	base      map[string]key
	hcache    map[string]hostRec
	digest    string
	vmList    map[string]vmRec
	vmT0      int64
	hostList  map[string]hostRec
	seen      map[string]string // path: what a pending action looked like last round
	reported  map[string]bool
	st        folderStats
	roundErr  int
	roundEnd  time.Time
	roundTook time.Duration
}

type action struct {
	a        act
	p        string
	new, old *key // to the side the action writes: what goes there, and what it replaces there
}

func newFolders(c foldersCfg) (*folders, error) {
	if !strings.HasPrefix(c.root, "/") {
		return nil, fmt.Errorf("-root %q: want an absolute VM path", c.root)
	}
	var err error
	if c.host, err = filepath.Abs(c.host); err != nil {
		return nil, err
	}
	if c.state, err = filepath.Abs(c.state); err != nil {
		return nil, err
	}
	if c.logf == nil {
		c.logf = log.New(os.Stderr, "folders: ", log.LstdFlags).Printf
	}
	if c.names == nil {
		c.names = []string{} // null would kill the agent's scan
	}
	f := &folders{st: folderStats{Refused: []refusal{}}, foldersCfg: c, base: map[string]key{}, hcache: map[string]hostRec{}, seen: map[string]string{}, reported: map[string]bool{}}
	for _, d := range []string{c.host, filepath.Join(c.state, "history")} {
		if err := os.MkdirAll(d, 0o755); err != nil {
			return nil, err
		}
	}
	b, err := os.ReadFile(filepath.Join(c.state, "base.json"))
	if err == nil {
		// an empty base would bring deleted files back and make every edit a conflict
		if err := json.Unmarshal(b, &f.base); err != nil {
			return nil, fmt.Errorf("%s/base.json cannot be read (%v); not starting (move it away to start over)", c.state, err)
		}
	} else if !os.IsNotExist(err) {
		return nil, err
	}
	// history is a rename: the state dir must be on the host folder's volume
	tmp, err := os.CreateTemp(c.host, syncTmpPrefix+"*.probe")
	if err != nil {
		return nil, err
	}
	tmp.Close()
	probe := filepath.Join(c.state, "history", ".probe")
	if err := os.Rename(tmp.Name(), probe); err != nil {
		os.Remove(tmp.Name())
		return nil, fmt.Errorf("-state must be on the same volume as -host (history is a rename): %v", err)
	}
	os.Remove(probe)
	f.sweepTemp(c.host)
	return f, nil
}

// sweepTemp removes our temp files left by a crash (regular files with our prefix only).
func (f *folders) sweepTemp(dir string) {
	ents, _ := os.ReadDir(dir)
	for _, e := range ents {
		p := filepath.Join(dir, e.Name())
		fi, err := os.Lstat(p)
		if err != nil {
			continue
		}
		if fi.Mode().IsRegular() && strings.HasPrefix(e.Name(), syncTmpPrefix) {
			os.Remove(p)
		} else if fi.Mode()&os.ModeType == os.ModeDir && !excludedName(e.Name(), f.names) {
			f.sweepTemp(p)
		}
	}
}

func (f *folders) abs(rel string) string { return filepath.Join(f.host, filepath.FromSlash(rel)) }

func (f *folders) fail(format string, a ...any) {
	msg := fmt.Sprintf(format, a...)
	f.logf("%s", msg)
	f.st.Errors++
	f.st.LastError = msg
	f.roundErr++
}

// run syncs until stop is closed (or after one round with once). Whatever ends a session (the link
// dropped, the agent refused the root, a host error) is logged and retried with a backoff.
func (f *folders) run(stop <-chan struct{}) error {
	backoff := 200 * time.Millisecond
	for {
		err := f.session(stop)
		if f.conn != nil {
			f.conn.c.Close()
			f.conn = nil
		}
		f.st.Connected = false
		f.writeStats()
		if f.once || err == nil {
			return err
		}
		if errors.Is(err, errWasUp) {
			backoff = 200 * time.Millisecond
		}
		f.logf("%v; reconnecting in %v", err, backoff)
		select {
		case <-stop:
			return nil
		case <-time.After(backoff):
		}
		backoff = min(backoff*2, 5*time.Second)
	}
}

// errWasUp marks an error of a session whose hello went through (the backoff starts over).
var errWasUp = errors.New("the link was up")

func (f *folders) session(stop <-chan struct{}) error {
	c, err := f.dial()
	if err != nil {
		return fmt.Errorf("dial: %w", err)
	}
	f.conn = c
	f.digest = "" // the agent's digest is per connection's listing
	if err := c.send(map[string]any{"op": "hello", "v": syncProto}, nil, 0); err != nil {
		return err
	}
	var hello struct{ V int }
	if err := c.recv(&hello, 0); err != nil {
		return err
	}
	if hello.V != syncProto {
		return fmt.Errorf("the agent speaks protocol %d, not %d", hello.V, syncProto)
	}
	f.logf("connected")
	f.st.Connected = true
	for {
		if err := f.round(); err != nil {
			return fmt.Errorf("%w: %w", errWasUp, err)
		}
		if f.once {
			if f.roundErr > 0 {
				return fmt.Errorf("%d errors in the round (last: %s)", f.roundErr, f.st.LastError)
			}
			if f.st.Pending > 0 {
				return fmt.Errorf("%d paths left for a later round (changing, or changed meanwhile)", f.st.Pending)
			}
			return nil
		}
		select {
		case <-stop:
			return nil
		default:
		}
		if err := c.send(map[string]any{"op": "wait", "timeout": f.wait.Seconds()}, nil, 0); err != nil {
			return fmt.Errorf("%w: %w", errWasUp, err)
		}
		var w struct{ Changed, Watching *bool }
		if err := c.recv(&w, f.wait); err != nil {
			return fmt.Errorf("%w: %w", errWasUp, err)
		}
		if w.Changed == nil || w.Watching == nil {
			return fmt.Errorf("%w: %w", errWasUp, linkErr{errors.New("wait: bad reply")})
		}
		// scanning at most about half the time, however often the VM says it changed
		if gap := time.Until(f.roundEnd.Add(max(200*time.Millisecond, f.roundTook))); gap > 0 {
			select {
			case <-stop:
				return nil
			case <-time.After(gap):
			}
		}
	}
}

// ---- scanning ------------------------------------------------------------------------------------

func (f *folders) scanVM() error {
	var prev any
	if f.digest != "" {
		prev = f.digest
	}
	if err := f.conn.send(map[string]any{"op": "scan", "root": f.root, "names": f.names, "prev": prev}, nil, 0); err != nil {
		return err
	}
	var m struct {
		Same    bool
		Digest  string
		T0      int64
		Entries map[string][]json.RawMessage
	}
	if err := f.conn.recv(&m, 0); err != nil {
		return err
	}
	f.vmT0 = m.T0
	if m.Same && f.digest != "" && m.Digest == f.digest {
		return nil
	}
	if m.Entries == nil || m.Digest == "" || len(m.Digest) > 128 {
		return linkErr{errors.New("scan: no entries or digest")}
	}
	out := make(map[string]vmRec, len(m.Entries))
	for p, r := range m.Entries {
		var rec vmRec
		var sha *string
		var mt, ino int64
		if len(r) != 7 || json.Unmarshal(r[0], &rec.T) != nil || json.Unmarshal(r[1], &rec.Size) != nil ||
			json.Unmarshal(r[2], &mt) != nil || json.Unmarshal(r[3], &ino) != nil || json.Unmarshal(r[4], &rec.X) != nil ||
			json.Unmarshal(r[5], &sha) != nil || json.Unmarshal(r[6], &rec.Ctime) != nil ||
			!strings.Contains("fdlou", rec.T) || len(rec.T) != 1 || rec.Size < 0 {
			return linkErr{fmt.Errorf("scan: bad entry for %q", p)}
		}
		if sha != nil {
			if b, err := hex.DecodeString(*sha); err != nil || len(b) != 32 || strings.ToLower(*sha) != *sha {
				return linkErr{fmt.Errorf("scan: bad sha for %q", p)}
			}
			rec.Sha = *sha
		}
		out[p] = rec
	}
	f.vmList, f.digest = out, m.Digest
	return nil
}

func (f *folders) scanHost() (map[string]hostRec, error) {
	out := map[string]hostRec{}
	var walk func(rel string) error
	walk = func(rel string) error {
		ents, err := os.ReadDir(f.abs(rel))
		if err != nil {
			if rel == "" {
				return err
			}
			out[rel] = hostRec{T: "u"} // not "empty": that would delete its files in the VM
			return nil
		}
		for _, e := range ents {
			if excludedName(e.Name(), f.names) {
				continue
			}
			p := e.Name()
			if rel != "" {
				p = rel + "/" + p
			}
			fi, err := os.Lstat(f.abs(p))
			if err != nil {
				continue // gone since the listing
			}
			m := fi.Mode()
			switch {
			case m.IsRegular():
				out[p] = f.hashHost(p, fi)
			case m&os.ModeType == os.ModeDir:
				out[p] = hostRec{T: "d"}
				if err := walk(p); err != nil {
					return err
				}
			case m&os.ModeSymlink != 0 || m&os.ModeIrregular != 0:
				out[p] = hostRec{T: "l"} // a symlink, a junction or another reparse point: never followed
			default:
				out[p] = hostRec{T: "o"}
			}
		}
		return nil
	}
	err := walk("")
	cache := make(map[string]hostRec, len(out))
	for p, r := range out {
		if r.T == "f" && r.Sha != "" {
			cache[p] = r
		}
	}
	f.hcache = cache
	return out, err
}

// hashHost: the record of a regular file, hashed only when its size or mtime changed. Sha "" when
// it changed while being read; T "u" when it cannot be read.
func (f *folders) hashHost(p string, fi os.FileInfo) hostRec {
	rec := hostRec{T: "f", Size: fi.Size(), Mtime: fi.ModTime().UnixNano()}
	if c, ok := f.hcache[p]; ok && c.Size == rec.Size && c.Mtime == rec.Mtime {
		return c
	}
	fh, err := os.Open(f.abs(p))
	if err != nil {
		if os.IsNotExist(err) {
			return hostRec{T: "f", Size: rec.Size, Mtime: rec.Mtime} // gone: a changing file
		}
		return hostRec{T: "u"}
	}
	defer fh.Close()
	same := func() bool {
		st, err := fh.Stat()
		return err == nil && st.Mode().IsRegular() && st.Size() == rec.Size && st.ModTime().UnixNano() == rec.Mtime
	}
	if !same() {
		return hostRec{T: "f", Size: rec.Size, Mtime: rec.Mtime}
	}
	h := sha256.New()
	if _, err := io.Copy(h, fh); err != nil {
		return hostRec{T: "u"}
	}
	if !same() {
		return hostRec{T: "f", Size: rec.Size, Mtime: rec.Mtime}
	}
	rec.Sha = hex.EncodeToString(h.Sum(nil))
	return rec
}

// ---- one round -----------------------------------------------------------------------------------

func (f *folders) round() error {
	t0 := time.Now()
	f.roundErr = 0
	vmDone := make(chan error, 1)
	go func() { vmDone <- f.scanVM() }()
	host, herr := f.scanHost()
	if err := <-vmDone; err != nil {
		return err
	}
	if herr != nil {
		return herr
	}
	f.hostList = host
	vm := f.vmList

	refused := map[string]string{}
	for p, r := range vm {
		if why := pathProblem(p); why != "" {
			refused[p] = why
		} else if why := map[string]string{"l": "vm-symlink", "o": "vm-special", "u": "vm-unreadable"}[r.T]; why != "" {
			refused[p] = why
		}
	}
	for p, r := range host {
		if why := pathProblem(p); why != "" {
			refused[p] = why
		} else if why := map[string]string{"l": "host-link", "o": "host-special", "u": "host-unreadable"}[r.T]; why != "" {
			refused[p] = why
		}
	}
	all := map[string]bool{}
	for p := range vm {
		all[p] = true
	}
	for p := range host {
		all[p] = true
	}
	var names []string
	for p := range all {
		if refused[p] == "" {
			names = append(names, p)
		}
	}
	for p, why := range collisions(names) {
		refused[p] = why
	}
	skipped := func(p string) bool {
		for ; p != ""; p, _, _ = cutLast(p) {
			if refused[p] != "" {
				return true
			}
		}
		return false
	}
	for p := range f.base {
		all[p] = true
	}
	paths := make([]string, 0, len(all))
	for p := range all {
		paths = append(paths, p)
	}
	sort.Strings(paths)

	baseChanged := false
	var acts []action
	seen := map[string]string{}
	pending := 0
	for _, p := range paths {
		if skipped(p) {
			continue
		}
		vr, vok := vm[p]
		hr, hok := host[p]
		if vok && vr.T == "f" && vr.Sha == "" || hok && hr.T == "f" && hr.Sha == "" {
			pending++ // being written: next round
			continue
		}
		var V, H, B *key
		if vok {
			V = &key{T: vr.T, Sha: vr.Sha, X: vr.X && vr.T == "f"}
		}
		if b, ok := f.base[p]; ok {
			B = &b
		}
		if hok {
			H = hostKey(&hr, B)
		}
		a := decide(V, H, B)
		switch a {
		case actNone:
			continue
		case actRecord:
			if V == nil {
				delete(f.base, p)
			} else {
				f.base[p] = *V
			}
			baseChanged = true
			continue
		case actTypeConflict:
			refused[p] = "type-conflict"
			continue
		}
		// acted on once a writer is done with it: the same in two rounds in a row, or old enough
		// on both sides (an absent side never is when the path was synced: a deletion waits)
		sig := fmt.Sprintf("%v|%v|%v|%v", vok, vr, hok, hr)
		seen[p] = sig
		quiet := int64(f.quiet)
		settled := (vok && (vr.T != "f" || f.vmT0-vr.Ctime >= quiet) || !vok && B == nil) &&
			(hok && (hr.T != "f" || time.Now().UnixNano()-hr.Mtime >= quiet) || !hok && B == nil)
		if !f.once && f.seen[p] != sig && !settled {
			pending++
			continue
		}
		switch a {
		case actToHost, actConflict:
			acts = append(acts, action{a, p, V, H})
		case actToVM:
			acts = append(acts, action{a, p, H, V})
		}
	}
	f.seen = seen
	f.st.Refused = f.st.Refused[:0]
	for p, why := range refused {
		f.st.Refused = append(f.st.Refused, refusal{p, why})
		if !f.reported[p+"\x00"+why] {
			f.reported[p+"\x00"+why] = true
			f.logf("refused %q: %s", p, why)
		}
	}
	sort.Slice(f.st.Refused, func(i, j int) bool { return f.st.Refused[i].Path < f.st.Refused[j].Path })

	done, err := f.apply(acts)
	if done > 0 || baseChanged {
		if err := writeJSONAtomic(filepath.Join(f.state, "base.json"), f.base); err != nil {
			return fmt.Errorf("base.json: %w", err) // not a link error: stop rather than redo
		}
	}
	f.st.Pending = pending + len(acts) - done
	f.st.Rounds++
	f.roundEnd = time.Now()
	f.roundTook = f.roundEnd.Sub(t0)
	f.st.LastRoundMs = f.roundTook.Milliseconds()
	f.writeStats()
	return err
}

func cutLast(p string) (string, string, bool) {
	i := strings.LastIndexByte(p, '/')
	if i < 0 {
		return "", p, false
	}
	return p[:i], p[i+1:], true
}

func (f *folders) writeStats() {
	if f.statsFile != "" {
		if err := writeJSONAtomic(f.statsFile, f.st); err != nil {
			f.logf("stats: %v", err)
		}
	}
}

func writeJSONAtomic(path string, v any) error {
	b, err := json.MarshalIndent(v, "", " ")
	if err != nil {
		return err
	}
	t, err := os.CreateTemp(filepath.Dir(path), ".tmp-"+filepath.Base(path)+"-*")
	if err != nil {
		return err
	}
	defer os.Remove(t.Name())
	_, err = t.Write(append(b, '\n'))
	if err == nil {
		err = t.Sync()
	}
	if cerr := t.Close(); err == nil {
		err = cerr
	}
	if err == nil {
		err = os.Rename(t.Name(), path)
	}
	return err
}

// ---- applying ------------------------------------------------------------------------------------

// apply: directories and files that appear (parents first), then file deletions, then directories
// that go (children first). Returns how many actions completed; an error only for the link.
func (f *folders) apply(acts []action) (int, error) {
	var first, filesOut, dirsOut, gets, puts []action
	for _, a := range acts {
		switch {
		case a.old != nil && a.old.T == "d" && (a.new == nil || a.new.T != "d"):
			dirsOut = append(dirsOut, a)
		case a.new == nil:
			filesOut = append(filesOut, a)
		default:
			first = append(first, a)
		}
	}
	done := 0
	for _, a := range first {
		switch {
		case a.new.T == "d":
			n, err := f.doOne(a)
			if done += n; err != nil {
				return done, err
			}
		case a.a == actToVM:
			puts = append(puts, a)
		default:
			gets = append(gets, a)
		}
	}
	n, err := f.fetch(gets)
	if done += n; err != nil {
		return done, err
	}
	n, err = f.put(puts)
	if done += n; err != nil {
		return done, err
	}
	sort.Slice(dirsOut, func(i, j int) bool { return dirsOut[i].p > dirsOut[j].p })
	for _, a := range append(filesOut, dirsOut...) {
		n, err := f.doOne(a)
		if done += n; err != nil {
			return done, err
		}
	}
	return done, nil
}

func (f *folders) setBase(p string, k *key) {
	if k == nil {
		delete(f.base, p)
	} else {
		f.base[p] = *k
	}
}

// hostErr: a host-side failure of one path (it is retried next round); a link error goes up.
func (f *folders) hostErr(p string, err error) error {
	if errors.As(err, new(linkErr)) {
		return err
	}
	if errors.Is(err, errChanged) {
		f.logf("host %q: %v", p, err)
	} else {
		f.fail("host %q: %v", p, err)
	}
	return nil
}

func (f *folders) doOne(a action) (int, error) {
	p, nw, old := a.p, a.new, a.old
	if a.a != actToVM {
		var err error
		switch {
		case old != nil && old.T == "f":
			if err = f.hostDelete(p, old); err == nil {
				f.st.Deletes++
			}
		case old != nil && old.T == "d":
			if !f.hostRmdir(p) {
				return 0, nil // not empty (yet): next round
			}
		}
		if err == nil && nw != nil && nw.T == "d" {
			_, err = f.safeDir(p, true)
		}
		if err != nil {
			return 0, f.hostErr(p, err)
		}
		if nw != nil && nw.T == "f" {
			return f.fetch([]action{{actToHost, p, nw, nil}})
		}
		f.setBase(p, nw)
		return 1, nil
	}
	if old != nil && (nw == nil || nw.T != old.T) {
		op := map[string]any{"op": "delete", "path": p, "expect": old}
		if old.T == "d" {
			op = map[string]any{"op": "rmdir", "path": p}
		}
		if r, err := f.vmOp(op); err != nil || r != "ok" {
			return 0, err
		}
		f.st.Deletes++
		old = nil
	}
	switch {
	case nw == nil:
	case nw.T == "d":
		if r, err := f.vmOp(map[string]any{"op": "mkdir", "path": p}); err != nil || r != "ok" {
			return 0, err
		}
	default:
		return f.put([]action{{actToVM, p, nw, old}})
	}
	f.setBase(p, nw)
	return 1, nil
}

func (f *folders) vmOp(m map[string]any) (string, error) {
	m["root"] = f.root
	if err := f.conn.send(m, nil, 0); err != nil {
		return "", err
	}
	var r struct{ R, Why string }
	if err := f.conn.recv(&r, 0); err != nil {
		return "", err
	}
	switch r.R {
	case "ok":
	case "changed", "notempty":
		f.logf("vm %s %q: %s %s (retry next round)", m["op"], m["path"], r.R, r.Why)
	default:
		f.fail("vm %s %q: %s %s", m["op"], m["path"], r.R, r.Why)
	}
	return r.R, nil
}

// put sends host files to the VM in batches of one "puts" each: the bytes follow the request and
// the agent answers once it read them all. A file is sent at its scan's size and sha256; one that
// changed since fails the agent's check ("changed") and is retried next round.
func (f *folders) put(acts []action) (int, error) {
	done := 0
	for i := 0; i < len(acts); {
		var batch []action
		var size int64
		for i < len(acts) && len(batch) < batchFiles && size < batchBytes {
			batch = append(batch, acts[i])
			size += f.hostList[acts[i].p].Size
			i++
		}
		files := make([]map[string]any, len(batch))
		for j, a := range batch {
			var expect any
			if a.old != nil {
				expect = a.old
			}
			files[j] = map[string]any{"path": a.p, "size": f.hostList[a.p].Size, "sha": a.new.Sha, "exec": a.new.X, "expect": expect}
		}
		body := func(w io.Writer) error {
			buf := make([]byte, 1<<20)
			for _, a := range batch {
				left := f.hostList[a.p].Size
				var rf *os.File
				if fi, err := os.Lstat(f.abs(a.p)); err == nil && fi.Mode().IsRegular() {
					rf, _ = os.Open(f.abs(a.p))
				}
				for rf != nil && left > 0 {
					k, err := rf.Read(buf[:min(int64(len(buf)), left)])
					if k > 0 {
						if _, werr := w.Write(buf[:k]); werr != nil {
							rf.Close()
							return werr
						}
						left -= int64(k)
					}
					if err != nil {
						break
					}
				}
				if rf != nil {
					rf.Close()
				}
				clear(buf)
				for left > 0 { // gone or shorter: zeros keep the stream in step; the agent's sha check refuses it
					k := min(int64(len(buf)), left)
					if _, err := w.Write(buf[:k]); err != nil {
						return err
					}
					left -= k
				}
			}
			return nil
		}
		if err := f.conn.send(map[string]any{"op": "puts", "root": f.root, "files": files}, body, size); err != nil {
			return done, err
		}
		var r struct{ Results []string }
		if err := f.conn.recv(&r, time.Duration(size)*time.Second/syncMinRate); err != nil {
			return done, err
		}
		if len(r.Results) != len(batch) {
			return done, linkErr{errors.New("puts: bad reply")}
		}
		for j, a := range batch {
			switch r.Results[j] {
			case "ok":
				f.setBase(a.p, a.new)
				f.st.UpFiles++
				f.st.UpBytes += f.hostList[a.p].Size
				done++
			case "changed":
				f.logf("vm put %q: changed (retry next round)", a.p)
			default:
				f.fail("vm put %q: %s", a.p, r.Results[j])
			}
		}
	}
	return done, nil
}

// fetch writes VM files on the host (and resolves conflicts first), in batches of one "get" each.
func (f *folders) fetch(acts []action) (int, error) {
	done := 0
	for i := 0; i < len(acts); {
		var ready []action
		var size int64
		for i < len(acts) && len(ready) < batchFiles && size < batchBytes {
			a := acts[i]
			i++
			if a.a == actConflict {
				cp, err := f.hostConflict(a.p, a.old)
				if err != nil {
					if err := f.hostErr(a.p, err); err != nil {
						return done, err
					}
					continue
				}
				f.st.Conflicts++
				f.logf("conflict %q: the VM's version wins; the host's is now %q", a.p, cp)
				a = action{actToHost, a.p, a.new, nil}
			}
			ready = append(ready, a)
			size += f.vmList[a.p].Size
		}
		if len(ready) == 0 {
			continue
		}
		paths := make([]string, len(ready))
		for j, a := range ready {
			paths[j] = a.p
		}
		if err := f.conn.send(map[string]any{"op": "get", "root": f.root, "paths": paths}, nil, 0); err != nil {
			return done, err
		}
		for _, a := range ready {
			var m struct {
				Path string
				Size *int64
				Err  *string
			}
			if err := f.conn.recv(&m, 0); err != nil {
				return done, err
			}
			if m.Path != a.p {
				return done, linkErr{fmt.Errorf("get: expected %q, got %q", a.p, m.Path)}
			}
			if m.Err != nil {
				f.logf("vm get %q: %s (retry next round)", a.p, *m.Err)
				continue
			}
			if m.Size == nil || *m.Size < 0 {
				return done, linkErr{fmt.Errorf("get %q: bad size", a.p)}
			}
			s := f.conn.stream(*m.Size)
			var err error
			if *m.Size != f.vmList[a.p].Size {
				err = drain(s)
				if err == nil {
					err = errChanged
				}
			} else {
				err = f.hostWrite(a.p, s, *m.Size, a.new.Sha, a.old)
			}
			if err != nil {
				if err := f.hostErr(a.p, err); err != nil {
					return done, err
				}
				continue
			}
			f.setBase(a.p, a.new)
			f.st.DownFiles++
			f.st.DownBytes += *m.Size
			done++
		}
		var end struct{ End bool }
		if err := f.conn.recv(&end, 0); err != nil {
			return done, err
		}
		if !end.End {
			return done, linkErr{errors.New("get: no end")}
		}
	}
	return done, nil
}

// ---- host writes (never through a link: every parent is checked to be a real directory) ---------

// safeDir returns the host directory rel (slash-separated, "" for the root), creating what is
// missing when create; an existing component that is not a real directory (a link, a junction, a
// file) is an error.
func (f *folders) safeDir(rel string, create bool) (string, error) {
	d := f.host
	if rel == "" {
		return d, nil
	}
	for _, c := range strings.Split(rel, "/") {
		d = filepath.Join(d, c)
		fi, err := os.Lstat(d)
		if os.IsNotExist(err) && create {
			if err = os.Mkdir(d, 0o755); err == nil || os.IsExist(err) {
				fi, err = os.Lstat(d)
			}
		}
		if err != nil {
			return "", err
		}
		if fi.Mode()&os.ModeType != os.ModeDir {
			return "", fmt.Errorf("%s: not a directory", d)
		}
	}
	return d, nil
}

// hostNow: what is at rel now (type and sha256; exec does not exist here).
func (f *folders) hostNow(rel string) (*key, error) {
	fi, err := os.Lstat(f.abs(rel))
	if os.IsNotExist(err) {
		return nil, nil
	}
	if err != nil {
		return nil, err
	}
	switch m := fi.Mode(); {
	case m.IsRegular():
		r := f.hashHost(rel, fi)
		return &key{T: "f", Sha: r.Sha}, nil
	case m&os.ModeType == os.ModeDir:
		return &key{T: "d"}, nil
	}
	return &key{T: "l"}, nil
}

// expectHost is the compare-and-swap before any replace, delete or rename on the host.
func (f *folders) expectHost(rel string, expect *key) error {
	cur, err := f.hostNow(rel)
	if err != nil {
		return err
	}
	if (cur == nil) != (expect == nil) || cur != nil && (cur.T != expect.T || cur.T == "f" && cur.Sha != expect.Sha) {
		return errChanged
	}
	return nil
}

// free returns name, or name with "-2", "-3"... before ext, that does not exist yet.
func free(dir, stem, ext string) string {
	p := filepath.Join(dir, stem+ext)
	for i := 2; ; i++ {
		if _, err := os.Lstat(p); os.IsNotExist(err) {
			return p
		}
		p = filepath.Join(dir, fmt.Sprintf("%s-%d%s", stem, i, ext))
	}
}

func stamp() string { return time.Now().Format("20060102-150405") }

// keep moves a host file into <state>/history/<stamp>/<path>.
func (f *folders) keep(rel string) error {
	dst := filepath.Join(f.state, "history", stamp(), filepath.FromSlash(rel))
	if err := os.MkdirAll(filepath.Dir(dst), 0o755); err != nil {
		return err
	}
	return os.Rename(f.abs(rel), free(filepath.Dir(dst), filepath.Base(dst), ""))
}

func (f *folders) hostDelete(rel string, expect *key) error {
	if _, err := f.safeDir(parentOf(rel), false); err != nil {
		return err
	}
	if err := f.expectHost(rel, expect); err != nil {
		return err
	}
	return f.keep(rel)
}

// hostRmdir: true when gone (or never there), false when not empty.
func (f *folders) hostRmdir(rel string) bool {
	if _, err := f.safeDir(parentOf(rel), false); err != nil {
		return os.IsNotExist(err)
	}
	fi, err := os.Lstat(f.abs(rel))
	if os.IsNotExist(err) {
		return true
	}
	if err != nil || fi.Mode()&os.ModeType != os.ModeDir {
		return false
	}
	return os.Remove(f.abs(rel)) == nil
}

// splitExt is Python's os.path.splitext on a name: leading dots are not an extension.
func splitExt(name string) (string, string) {
	i := strings.LastIndexByte(name, '.')
	if i <= 0 || strings.Trim(name[:i], ".") == "" {
		return name, ""
	}
	return name[:i], name[i:]
}

func (f *folders) hostConflict(rel string, expect *key) (string, error) {
	d, err := f.safeDir(parentOf(rel), false)
	if err != nil {
		return "", err
	}
	if err := f.expectHost(rel, expect); err != nil {
		return "", err
	}
	_, name, _ := cutLast(rel)
	stem, ext := splitExt(name)
	dst := free(d, stem+".sync-conflict-"+stamp()+"-host", ext)
	if err := os.Rename(f.abs(rel), dst); err != nil {
		return "", err
	}
	return filepath.Base(dst), nil
}

func parentOf(rel string) string { d, _, _ := cutLast(rel); return d }

// hostWrite installs n bytes from s at rel when they hash to sha, replacing what is there only
// when it is still expect (nil: nothing); the replaced file goes to history. s is always read to
// its end, so the link stays in step.
func (f *folders) hostWrite(rel string, s *io.LimitedReader, n int64, sha string, expect *key) (err error) {
	var tmp *os.File
	defer func() {
		if derr := drain(s); derr != nil {
			err = derr // the link broke: that is what matters now
		}
		if tmp != nil {
			tmp.Close()
			os.Remove(tmp.Name())
		}
	}()
	d, err := f.safeDir(parentOf(rel), true)
	if err != nil {
		return err
	}
	if tmp, err = os.CreateTemp(d, syncTmpPrefix+"*.tmp"); err != nil {
		return err
	}
	h := sha256.New()
	if _, err = io.Copy(io.MultiWriter(tmp, h), s); err != nil {
		return err
	}
	if err = tmp.Sync(); err != nil {
		return err
	}
	if err = tmp.Close(); err != nil {
		return err
	}
	if s.N != 0 || hex.EncodeToString(h.Sum(nil)) != sha {
		return fmt.Errorf("%w: content does not match its sha256", errChanged)
	}
	if err = f.expectHost(rel, expect); err != nil {
		return err
	}
	if expect != nil {
		if err = f.keep(rel); err != nil {
			return err
		}
	}
	// a file saved there since the check would be replaced silently by the rename: look once more
	// (a short window remains; sync.py closes it with link(2), which NTFS volumes may lack)
	if _, err := os.Lstat(f.abs(rel)); err == nil {
		return fmt.Errorf("%w: the target was written meanwhile", errChanged)
	}
	if err = os.Rename(tmp.Name(), f.abs(rel)); err != nil {
		return err
	}
	tmp = nil
	if df, err := os.Open(d); err == nil { // the directory entry durable (fails on Windows: ignored)
		df.Sync()
		df.Close()
	}
	return nil
}

// ---- the command ---------------------------------------------------------------------------------

func cmdFolders(args []string) error {
	fs := flag.NewFlagSet("folders", flag.ExitOnError)
	sock := fs.String("sock", "", "OpenVMM's --virtio-vsock-path socket of the VM")
	port := fs.Int("port", 0, "the agent's vsock port (with -sock)")
	connect := fs.String("connect", "", "unix:PATH of an agent (tests), instead of -sock/-port")
	root := fs.String("root", "", "the VM folder (absolute, under the agent's --base)")
	host := fs.String("host", "", "the host folder")
	state := fs.String("state", "", "state dir (base.json, history/); on the host folder's volume")
	statsF := fs.String("stats", "", "JSON stats written after each round (default <state>/stats.json)")
	exclude := fs.String("exclude", strings.Join(defaultExclude, ","), "names never synced (comma-separated)")
	once := fs.Bool("once", false, "one round, then exit (non-zero on an error)")
	wait := fs.Duration("wait", time.Second, "the agent's wait between rounds (also the host's poll interval)")
	quiet := fs.Duration("quiet", time.Second, "a change is acted on when this old, or seen the same in two rounds")
	ioTmo := fs.Duration("io-timeout", 30*time.Second, "a frame or file may stall this long before the link is dropped")
	fs.Parse(args)
	if *root == "" || *host == "" || *state == "" || (*sock == "") == (*connect == "") || *sock != "" && *port == 0 {
		return errors.New("usage: folders (-sock <base> -port <n> | -connect unix:PATH) -root <vm dir> -host <dir> -state <dir> [-stats f] [-once]")
	}
	dial := func() (*syncConn, error) {
		if *sock != "" {
			c, br, err := hybridDial(*sock, *port, 5*time.Second)
			if err != nil {
				return nil, err
			}
			return &syncConn{c: c, r: br, w: c, dl: c, tmo: *ioTmo}, nil
		}
		path, ok := strings.CutPrefix(*connect, "unix:")
		if !ok {
			return nil, fmt.Errorf("-connect %q: want unix:PATH", *connect)
		}
		c, err := net.DialTimeout("unix", path, 5*time.Second)
		if err != nil {
			return nil, err
		}
		return &syncConn{c: c, r: bufio.NewReaderSize(c, 1<<20), w: c, dl: c, tmo: *ioTmo}, nil
	}
	if *statsF == "" {
		*statsF = filepath.Join(*state, "stats.json")
	}
	names := []string{}
	for _, n := range strings.Split(*exclude, ",") {
		if n = strings.TrimSpace(n); n != "" {
			names = append(names, n)
		}
	}
	f, err := newFolders(foldersCfg{dial: dial, root: *root, host: *host, state: *state, statsFile: *statsF,
		names: names, wait: *wait, quiet: *quiet, once: *once})
	if err != nil {
		return err
	}
	return f.run(make(chan struct{}))
}
