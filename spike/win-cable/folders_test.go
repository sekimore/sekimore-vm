package main

import (
	"bufio"
	"bytes"
	"encoding/binary"
	"encoding/json"
	"strings"
	"testing"
)

func TestSyncFrameCodec(t *testing.T) {
	b, err := appendSyncFrame(nil, map[string]any{"op": "hello", "v": 2})
	if err != nil {
		t.Fatal(err)
	}
	b, _ = appendSyncFrame(b, map[string]any{"op": "scan", "path": "é/a"})
	r := bufio.NewReader(bytes.NewReader(append(b, 0xde, 0xad))) // two frames then raw bytes
	for _, want := range []string{"hello", "scan"} {
		f, err := readSyncFrame(r)
		var m map[string]any
		if err != nil || json.Unmarshal(f, &m) != nil || m["op"] != want {
			t.Fatalf("frame %q: %s %v", want, f, err)
		}
	}
	if rest := make([]byte, 2); r.Buffered() != 2 {
		t.Fatalf("raw bytes after the frames: %d buffered", r.Buffered())
	} else if r.Read(rest); rest[0] != 0xde {
		t.Fatal("raw bytes lost")
	}
	frame := func(body string) []byte { return binary.BigEndian.AppendUint32(nil, uint32(len(body))) }
	if _, err := readSyncFrame(bytes.NewReader(append(frame("[1]"), "[1]"...))); err == nil {
		t.Fatal("a list frame accepted")
	}
	if _, err := readSyncFrame(bytes.NewReader(binary.BigEndian.AppendUint32(nil, syncMaxFrame+1))); err == nil {
		t.Fatal("an oversized frame accepted")
	}
	if _, err := readSyncFrame(bytes.NewReader(append(frame(`{"a":1}`), `{"a"`...))); err == nil {
		t.Fatal("a short frame accepted")
	}
}

func TestKeyJSON(t *testing.T) {
	b, _ := json.Marshal(map[string]key{"a": {T: "f", Sha: "ab", X: true}, "d": {T: "d"}})
	if string(b) != `{"a":["f","ab",true],"d":["d",null,false]}` {
		t.Fatal(string(b))
	}
	var m map[string]key
	if err := json.Unmarshal(b, &m); err != nil || m["a"] != (key{"f", "ab", true}) || m["d"] != (key{T: "d"}) {
		t.Fatal(m, err)
	}
	if json.Unmarshal([]byte(`{"a":["f"]}`), &m) == nil {
		t.Fatal("a short key accepted")
	}
}

func TestNameRules(t *testing.T) {
	for name, want := range map[string]string{
		"ok.txt": "", "é.txt": "", ".bashrc": "", "con.d": "windows-name",
		"aux.txt": "windows-name", "AUX": "windows-name", "Com1.log": "windows-name", "com10": "", "lpt9 .x": "windows-name",
		"a:b": "windows-name", `a\b`: "windows-name", "a?": "windows-name", "x.": "windows-name", "x ": "windows-name",
		"a\x01b": "control-char", "a\x7fb": "control-char", strings.Repeat("é", 128): "name-too-long",
		strings.Repeat("e", 255): "", "": "invalid-name", ".": "invalid-name", "..": "invalid-name",
		"bad�": "not-utf8", "bad\xff": "not-utf8",
	} {
		if got := nameProblem(name); got != want {
			t.Errorf("nameProblem(%q) = %q, want %q", name, got, want)
		}
	}
	for p, want := range map[string]string{
		"a/b/c.txt": "", "/a": "invalid-path", "a//b": "invalid-name", "a/aux/b": "windows-name",
		strings.Repeat("abcdefghi/", 101): "path-too-long",
	} {
		if got := pathProblem(p); got != want {
			t.Errorf("pathProblem(%q) = %q, want %q", p, got, want)
		}
	}
	got := collisions([]string{"A.txt", "a.txt", "b.txt", "Dir", "dir", "dir/x", "Dir/x", "É", "é", "é", "ok"})
	for _, p := range []string{"A.txt", "a.txt", "Dir", "dir", "dir/x", "Dir/x", "É", "é"} {
		if got[p] != "collision-case" {
			t.Errorf("collision of %q not found: %v", p, got)
		}
	}
	for _, p := range []string{"b.txt", "ok", "é"} { // NFD is another name on NTFS
		if got[p] != "" {
			t.Errorf("%q reported: %v", p, got)
		}
	}
	for name, want := range map[string]bool{".git": true, ".GIT": true, "node_modules": true, ".ds_store": true,
		"._x": true, ".sekimore-sync-1.tmp": true, "git": false, "x.git": false} {
		if excludedName(name, defaultExclude) != want {
			t.Errorf("excludedName(%q) != %v", name, want)
		}
	}
	for name, want := range map[string][2]string{"a.txt": {"a", ".txt"}, ".bashrc": {".bashrc", ""}, "a.b.c": {"a.b", ".c"},
		"..x": {"..x", ""}, "Makefile": {"Makefile", ""}, "x.": {"x", "."}} {
		if s, e := splitExt(name); s != want[0] || e != want[1] {
			t.Errorf("splitExt(%q) = %q %q", name, s, e)
		}
	}
}

func TestDecide(t *testing.T) {
	f1, f2, f3 := &key{"f", "1", false}, &key{"f", "2", false}, &key{"f", "3", false}
	x1, d := &key{"f", "1", true}, &key{T: "d"}
	for _, c := range []struct {
		name    string
		v, h, b *key
		want    act
	}{
		{"in sync", f1, f1, f1, actNone},
		{"all absent", nil, nil, nil, actNone},
		{"new on both, same", f1, f1, nil, actRecord},
		{"same content, VM exec, no base (first sync)", x1, f1, nil, actRecord},
		{"chmod +x in the VM", x1, f1, f1, actRecord},
		{"deleted on both", nil, nil, f1, actRecord},
		{"new in the VM", f1, nil, nil, actToHost},
		{"edited in the VM", f2, f1, f1, actToHost},
		{"deleted in the VM", nil, f1, f1, actToHost},
		{"new on the host", nil, f1, nil, actToVM},
		{"edited on the host", f1, f2, f1, actToVM},
		{"deleted on the host", f1, nil, f1, actToVM},
		{"dir new in the VM", d, nil, nil, actToHost},
		{"deleted in the VM, edited on the host: keep the edit", nil, f2, f1, actToVM},
		{"edited in the VM, deleted on the host: keep the edit", f2, nil, f1, actToHost},
		{"both edited", f2, f3, f1, actConflict},
		{"both new, differ", f2, f3, nil, actConflict},
		{"file in the VM, dir on the host", f2, d, nil, actTypeConflict},
	} {
		if got := decide(c.v, c.h, c.b); got != c.want {
			t.Errorf("%s: got %d, want %d", c.name, got, c.want)
		}
	}
}

func TestHostKeyExec(t *testing.T) {
	base := &key{"f", "1", true}
	if k := hostKey(&hostRec{T: "f", Sha: "1"}, base); !k.X {
		t.Error("content unchanged (a touch): the base's exec bit is lost")
	}
	if k := hostKey(&hostRec{T: "f", Sha: "2"}, base); k.X {
		t.Error("new content: exec should be false")
	}
	if k := hostKey(&hostRec{T: "f", Sha: "1"}, nil); k.X {
		t.Error("no base: exec should be false")
	}
	if k := hostKey(&hostRec{T: "d"}, base); *k != (key{T: "d"}) {
		t.Error("dir key", k)
	}
	if hostKey(nil, base) != nil {
		t.Error("absent")
	}
	// a touch on the host of an exec file: no action at all
	if a := decide(base, hostKey(&hostRec{T: "f", Sha: "1"}, base), base); a != actNone {
		t.Errorf("touch: act %d", a)
	}
}
