package main

import (
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"flag"
	"fmt"
	"io"
	"log"
	"net/http"
	"net/url"
	"os"
	"path/filepath"
	"regexp"
	"strings"
	"sync"
	"time"
)

// aptcache: an HTTP proxy for apt in the provisioning VMs that keeps Debian's packages between
// builds. It listens on the vsock sockets of those boots only (unix:<base>_<port>), so no other VM
// and nothing on the network reaches it.
//
// Only this process writes the cache, with what it fetched itself over HTTPS from Debian's archive:
// a guest names a package, it never supplies one. Only packages are kept (pool/...deb, whose names
// carry their version). The indexes (dists/...) are fetched each time, so an update shows at once,
// and apt judges every package by the hash in the signed index, from the cache or not.

var (
	aptHosts = map[string]bool{"deb.debian.org": true, "security.debian.org": true}
	aptPath  = regexp.MustCompile(`^/debian(-security)?/(pool|dists)/[A-Za-z0-9._+~%:/=-]+$`)
	aptDeb   = regexp.MustCompile(`^/debian(-security)?/pool/.+\.deb$`)
)

const (
	aptKeep = 45 * 24 * time.Hour // a package that no build asked for in this time is removed
	aptMax  = 4 << 30             // bytes; a build takes about 0.3 GB. Beyond it nothing more is kept
)

type aptCache struct {
	dir, statsFile string
	client         *http.Client
	lg             *log.Logger

	mu                   sync.Mutex
	size                 int64 // of the folder
	hits, misses         int
	hitBytes, missBytes  int64
	otherBytes, failures int64
}

func cmdAptCache(args []string) error {
	fs := flag.NewFlagSet("aptcache", flag.ExitOnError)
	listen := fs.String("listen", "", "unix:<path>, several with commas")
	dir := fs.String("dir", "", "the cache's folder")
	stats := fs.String("stats", "", "write what was served to this file")
	fs.Parse(args)
	if *listen == "" || *dir == "" {
		return errors.New("usage: aptcache -listen unix:<path>[,unix:<path>] -dir <folder> [-stats <file>]")
	}
	c, err := newAptCache(*dir, log.New(os.Stderr, "aptcache: ", log.LstdFlags))
	if err != nil {
		return err
	}
	c.statsFile = *stats
	done := make(chan error)
	for _, spec := range strings.Split(*listen, ",") {
		p, ok := strings.CutPrefix(spec, "unix:")
		if !ok {
			return fmt.Errorf("listen %q: only unix:<path>", spec)
		}
		l, err := listenUnix(p)
		if err != nil {
			return err
		}
		go func() { done <- (&http.Server{Handler: c, ReadHeaderTimeout: 30 * time.Second}).Serve(l) }()
	}
	return <-done
}

func newAptCache(dir string, lg *log.Logger) (*aptCache, error) {
	if err := os.MkdirAll(dir, 0o700); err != nil {
		return nil, err
	}
	es, err := os.ReadDir(dir)
	if err != nil {
		return nil, err
	}
	var size int64
	for _, e := range es {
		fi, err := e.Info()
		if err != nil {
			continue
		}
		// a .part is a download that did not end
		if strings.HasSuffix(e.Name(), ".part") || time.Since(fi.ModTime()) > aptKeep {
			os.Remove(filepath.Join(dir, e.Name()))
			continue
		}
		size += fi.Size()
	}
	tr := http.DefaultTransport.(*http.Transport).Clone()
	tr.ResponseHeaderTimeout = 60 * time.Second
	tr.DisableCompression = true // the bytes as the archive has them
	return &aptCache{dir: dir, size: size, lg: lg, client: &http.Client{Transport: tr, CheckRedirect: func(r *http.Request, via []*http.Request) error {
		if r.URL.Scheme != "https" || len(via) > 5 {
			return fmt.Errorf("redirect to %s refused", r.URL)
		}
		return nil
	}}}, nil
}

func (c *aptCache) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	p := r.URL.EscapedPath()
	if (r.Method != http.MethodGet && r.Method != http.MethodHead) || r.URL.Scheme != "http" || !aptHosts[r.URL.Host] ||
		r.URL.RawQuery != "" || !aptPath.MatchString(p) || strings.Contains(r.URL.Path, "..") {
		c.lg.Printf("refused %s %s", r.Method, r.URL)
		http.Error(w, "only Debian's archive", http.StatusForbidden)
		return
	}
	src := "https://" + r.URL.Host + p
	if r.Method == http.MethodGet && aptDeb.MatchString(p) {
		c.deb(w, r, src)
		return
	}
	res, err := c.fetch(r, src, "If-Modified-Since", "If-None-Match", "If-Range", "Range")
	if err != nil {
		c.failed(w, src, err)
		return
	}
	defer res.Body.Close()
	copyHeader(w, res)
	w.WriteHeader(res.StatusCode)
	n, _ := io.Copy(w, res.Body)
	c.mu.Lock()
	c.otherBytes += n
	c.mu.Unlock()
}

func (c *aptCache) deb(w http.ResponseWriter, r *http.Request, src string) {
	sum := sha256.Sum256([]byte(src))
	file := filepath.Join(c.dir, hex.EncodeToString(sum[:])+".deb")
	if f, err := os.Open(file); err == nil {
		defer f.Close()
		fi, err := f.Stat()
		if err == nil {
			now := time.Now()
			os.Chtimes(file, now, now)
			c.count(&c.hits, &c.hitBytes, fi.Size())
			w.Header().Set("Content-Type", "application/vnd.debian.binary-package")
			// no date: it would be the cache's, and apt keeps it on the package
			http.ServeContent(w, r, "", time.Time{}, f)
			return
		}
	}
	// the whole package, whatever part apt asks for: what is kept is always complete
	res, err := c.fetch(r, src)
	if err != nil {
		c.failed(w, src, err)
		return
	}
	defer res.Body.Close()
	copyHeader(w, res)
	w.WriteHeader(res.StatusCode)
	if res.StatusCode != http.StatusOK || res.ContentLength <= 0 || !c.room(res.ContentLength) {
		io.Copy(w, res.Body)
		return
	}
	t, err := os.CreateTemp(c.dir, "*.part")
	if err != nil {
		c.lg.Printf("not kept: %v", err)
		io.Copy(w, res.Body)
		return
	}
	n, err := io.Copy(io.MultiWriter(w, t), res.Body)
	if e := t.Close(); err == nil {
		err = e
	}
	if err == nil && n == res.ContentLength {
		// two VMs may fetch the same one: the first is kept, and Windows refuses the second while it is read
		err = os.Rename(t.Name(), file)
	}
	if err != nil || n != res.ContentLength {
		os.Remove(t.Name())
		c.room(-res.ContentLength)
		c.lg.Printf("not kept: %s: %d of %d bytes, %v", src, n, res.ContentLength, err)
	}
	c.count(&c.misses, &c.missBytes, n)
}

func (c *aptCache) fetch(r *http.Request, src string, pass ...string) (*http.Response, error) {
	u, err := url.Parse(src)
	if err != nil {
		return nil, err
	}
	q, err := http.NewRequestWithContext(r.Context(), r.Method, u.String(), nil)
	if err != nil {
		return nil, err
	}
	q.Header.Set("User-Agent", "sekivm-aptcache")
	for _, h := range pass {
		if v := r.Header.Get(h); v != "" {
			q.Header.Set(h, v)
		}
	}
	return c.client.Do(q)
}

func (c *aptCache) failed(w http.ResponseWriter, src string, err error) {
	c.lg.Printf("%s: %v", src, err)
	c.mu.Lock()
	c.failures++
	c.mu.Unlock()
	http.Error(w, "the archive did not answer", http.StatusBadGateway)
}

// room takes n bytes of what the folder may hold; a negative n gives them back
func (c *aptCache) room(n int64) bool {
	c.mu.Lock()
	defer c.mu.Unlock()
	if c.size+n > aptMax {
		return false
	}
	c.size += n
	return true
}

func (c *aptCache) count(n *int, bytes *int64, size int64) {
	c.mu.Lock()
	defer c.mu.Unlock()
	*n++
	*bytes += size
	if c.statsFile != "" {
		os.WriteFile(c.statsFile, []byte(c.stats()+"\n"), 0o600)
	}
}

// stats: under c.mu
func (c *aptCache) stats() string {
	return fmt.Sprintf("%d packages (%d MB) from the cache, %d (%d MB) from Debian, indexes %d MB, %d failed",
		c.hits, c.hitBytes/1e6, c.misses, c.missBytes/1e6, c.otherBytes/1e6, c.failures)
}

func copyHeader(w http.ResponseWriter, res *http.Response) {
	for _, h := range []string{"Content-Type", "Content-Length", "Content-Range", "Accept-Ranges", "Last-Modified", "Etag"} {
		if v := res.Header.Get(h); v != "" {
			w.Header().Set(h, v)
		}
	}
}
