package main

import (
	"crypto/tls"
	"io"
	"log"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

// aptWorld: the proxy in front of a stand-in for Debian's archive; get sends what apt sends to a proxy
func aptWorld(t *testing.T, dir string, up http.HandlerFunc) (c *aptCache, get func(url string, hdr ...string) (int, string)) {
	t.Helper()
	s := httptest.NewTLSServer(up)
	t.Cleanup(s.Close)
	c, err := newAptCache(dir, log.New(io.Discard, "", 0))
	if err != nil {
		t.Fatal(err)
	}
	c.client.Transport = &http.Transport{TLSClientConfig: &tls.Config{InsecureSkipVerify: true},
		Dial: func(_, _ string) (net.Conn, error) { return net.Dial("tcp", s.Listener.Addr().String()) }}
	return c, func(url string, hdr ...string) (int, string) {
		r := httptest.NewRequest("GET", url, nil)
		for i := 0; i+1 < len(hdr); i += 2 {
			r.Header.Set(hdr[i], hdr[i+1])
		}
		w := httptest.NewRecorder()
		c.ServeHTTP(w, r)
		return w.Code, w.Body.String()
	}
}

const aptPkg = "http://deb.debian.org/debian/pool/main/j/jq/jq_1.7.1-6%2bdeb13u1_amd64.deb"

func TestAptCacheKeepsPackagesNotIndexes(t *testing.T) {
	dir, n := t.TempDir(), map[string]int{}
	up := func(w http.ResponseWriter, r *http.Request) {
		n[r.URL.EscapedPath()]++
		if r.TLS == nil {
			t.Error("not over HTTPS")
		}
		io.WriteString(w, "body of "+r.Host+r.URL.EscapedPath())
	}
	_, get := aptWorld(t, dir, up)
	idx := "http://deb.debian.org/debian/dists/trixie/InRelease"
	for i := 0; i < 2; i++ {
		if code, b := get(aptPkg); code != 200 || b != "body of deb.debian.org/debian/pool/main/j/jq/jq_1.7.1-6%2bdeb13u1_amd64.deb" {
			t.Fatal(i, code, b)
		}
		get(idx)
	}
	// a later build, with a part already there
	c, get := aptWorld(t, dir, up)
	if code, b := get(aptPkg, "Range", "bytes=5-"); code != 206 || !strings.HasPrefix(b, "of deb") {
		t.Fatal(code, b)
	}
	if n["/debian/pool/main/j/jq/jq_1.7.1-6%2bdeb13u1_amd64.deb"] != 1 || n["/debian/dists/trixie/InRelease"] != 2 {
		t.Fatal(n)
	}
	if s := c.stats(); !strings.HasPrefix(s, "1 packages (0 MB) from the cache, 0 (0 MB) from Debian") {
		t.Fatal(s)
	}
}

func TestAptCacheKeepsOnlyWholePackages(t *testing.T) {
	dir, n := t.TempDir(), 0
	_, get := aptWorld(t, dir, func(w http.ResponseWriter, r *http.Request) {
		n++
		switch n {
		case 1: // cut short
			w.Header().Set("Content-Length", "100")
			io.WriteString(w, "half")
		case 2:
			http.Error(w, "busy", 503)
		default:
			if r.Header.Get("Range") != "" {
				t.Error("asked for a part")
			}
			io.WriteString(w, "whole")
		}
	})
	get(aptPkg)
	if code, _ := get(aptPkg); code != 503 {
		t.Fatal(code)
	}
	if es, _ := os.ReadDir(dir); len(es) != 0 {
		t.Fatal("kept", es)
	}
	if code, b := get(aptPkg, "Range", "bytes=2-"); code != 200 || b != "whole" {
		t.Fatal(code, b)
	}
	if es, _ := os.ReadDir(dir); len(es) != 1 {
		t.Fatal(es)
	}
}

func TestAptCacheRefuses(t *testing.T) {
	_, get := aptWorld(t, t.TempDir(), func(w http.ResponseWriter, r *http.Request) { t.Error("fetched", r.Host, r.URL) })
	for _, u := range []string{
		"http://example.org/debian/pool/a.deb", "http://127.0.0.1/debian/pool/a.deb", "http://deb.debian.org:8080/debian/pool/a.deb",
		"http://deb.debian.org/other/a.deb", "http://deb.debian.org/debian/pool/../../a.deb", "http://deb.debian.org/debian/pool/%2e%2e/a.deb",
		"http://deb.debian.org/debian/pool/a.deb?x=1", "https://deb.debian.org/debian/pool/a.deb", "/debian/pool/a.deb",
	} {
		if code, _ := get(u); code != 403 {
			t.Error(u, code)
		}
	}
}

func TestAptCacheHasAnEnd(t *testing.T) {
	dir := t.TempDir()
	c, get := aptWorld(t, dir, func(w http.ResponseWriter, r *http.Request) { io.WriteString(w, "whole") })
	c.size = aptMax - 4
	if code, b := get(aptPkg); code != 200 || b != "whole" {
		t.Fatal(code, b)
	}
	if es, _ := os.ReadDir(dir); len(es) != 0 {
		t.Fatal(es)
	}
}

func TestAptCachePrunes(t *testing.T) {
	dir := t.TempDir()
	old := time.Now().Add(-aptKeep - time.Hour)
	for _, f := range []string{"old.deb", "new.deb", "x.part"} {
		os.WriteFile(filepath.Join(dir, f), []byte("x"), 0o600)
	}
	os.Chtimes(filepath.Join(dir, "old.deb"), old, old)
	aptWorld(t, dir, nil)
	es, _ := os.ReadDir(dir)
	if len(es) != 1 || es[0].Name() != "new.deb" {
		t.Fatal(es)
	}
}
