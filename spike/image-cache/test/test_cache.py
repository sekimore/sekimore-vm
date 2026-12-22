"""Unit tests: the cache in-process against the stdlib mock registry (test/mockreg.py).

Run from spike/image-cache:  python3 -m unittest discover -s test -v
Wires are told apart by source address: wire a = 127.0.0.2, wire b = 127.0.0.3.
"""
import http.client
import os
import socket
import ssl
import sys
import tempfile
import threading
import time
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
sys.path.insert(0, HERE)

import cache  # noqa: E402
import mockreg  # noqa: E402
from regclient import Client  # noqa: E402

A, B, STRANGER = "127.0.0.2", "127.0.0.3", "127.0.0.4"


class CacheTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        if not os.environ.get("CACHE_LOG"):
            cache.log = lambda **kv: None
        cls.tmp = tempfile.TemporaryDirectory()
        cls.ca = os.path.join(cls.tmp.name, "ca")
        cache.make_ca(cls.ca)
        cls.certs = os.path.join(cls.tmp.name, "certs")

    @classmethod
    def tearDownClass(cls):
        cls.tmp.cleanup()

    def setUp(self):
        reg = mockreg.Registry("reg.test", "cdn.test")
        reg.repo("team-a/secret", readers={"alice"})
        reg.repo("team-b/other", readers={"bob"})
        reg.repo("library/pub", public=True)
        reg.repo("library/big", public=True)
        base = b"base layer " * 1000
        self.secret_layer = b"alice's private layer " * 500
        self.secret = reg.push_image("team-a/secret", "1", [base, self.secret_layer])
        self.pub = reg.push_image("library/pub", "1", [base, b"public layer " * 700])
        self.big = [os.urandom(1 << 20) for _ in range(3)]
        reg.push_image("library/big", "1", self.big)
        rport, cport, self.servers = mockreg.start(reg)
        self.reg = reg
        self.store = tempfile.TemporaryDirectory()
        self.cfg = {
            "listen": "127.0.0.1:0", "store": self.store.name, "cap_bytes": 64 << 20,
            "ca_dir": self.ca, "cert_dir": self.certs,
            "wires": [{"name": "a", "net": A + "/32", "hosts": ["reg.test", "other.test"]},
                      {"name": "b", "net": B + "/32", "hosts": ["reg.test"]}],
            "upstreams": {"reg.test": f"http://127.0.0.1:{rport}",
                          "other.test": f"http://127.0.0.1:{rport}",
                          "cdn.test": f"http://127.0.0.1:{cport}"},
        }
        self.start_cache()

    def start_cache(self):
        self.srv = cache.Server(self.cfg)
        self.port = self.srv.server_address[1]
        threading.Thread(target=self.srv.serve_forever, daemon=True).start()

    def tearDown(self):
        self.srv.shutdown()
        self.srv.server_close()
        for s in self.servers:
            s.shutdown()
            s.server_close()
        self.store.cleanup()

    def client(self, src, user=None):
        return Client("127.0.0.1", self.port, os.path.join(self.ca, "ca.crt"), src=src,
                      user=user, pw=f"{user}-pw" if user else None)

    def stored(self, digest):
        return self.srv.store.has(digest.split(":", 1)[1])

    # ------------------------------------------------------------ authorization

    def test_private_pull_then_cache_hit(self):
        a = self.client(A, "alice")
        st, blobs = a.pull("reg.test", "team-a/secret", "1")
        self.assertEqual(st, 200)
        self.assertEqual(len(blobs), 3)
        self.assertEqual(self.reg.counts["cdn_get"], 3)
        self.assertTrue(self.stored(self.secret[1][1]))
        self.reg.reset_counts()
        st, blobs = self.client(A, "alice").pull("reg.test", "team-a/secret", "1")
        self.assertEqual(st, 200)
        self.assertEqual((self.reg.counts["cdn_get"], self.reg.counts["blob_get"]), (0, 0))
        self.assertEqual(self.reg.counts["blob_head"], 3)   # one authorization HEAD per blob
        self.assertEqual(self.srv.counters.get("hit"), 3)

    def test_b_without_credentials_cannot_pull_a_private_image(self):
        self.assertEqual(self.client(A, "alice").pull("reg.test", "team-a/secret", "1")[0], 200)
        layer = self.secret[1][1]
        self.assertTrue(self.stored(layer))           # non-vacuous: the blob is in the store
        st, _ = self.client(B).pull("reg.test", "team-a/secret", "1")
        self.assertEqual(st, 401)
        st, hd, body = self.client(B).get("reg.test", f"/v2/team-a/secret/blobs/{layer}")
        self.assertEqual(st, 401)
        self.assertIn("bearer", hd.get("www-authenticate", "").lower())
        self.assertNotIn(self.secret_layer[:20], body)

    def test_b_with_other_credentials_cannot_read_a_private_blob(self):
        self.client(A, "alice").pull("reg.test", "team-a/secret", "1")
        layer = self.secret[1][1]
        self.assertTrue(self.stored(layer))
        st, _, body = self.client(B, "bob").get("reg.test", f"/v2/team-a/secret/blobs/{layer}")
        self.assertEqual(st, 401)
        self.assertNotIn(self.secret_layer[:20], body)
        st, _, body = self.client(B, "bob").get("reg.test", f"/v2/team-b/other/blobs/{layer}")
        self.assertEqual(st, 404)
        self.assertNotIn(self.secret_layer[:20], body)

    def test_private_digest_under_a_public_repo_name_is_refused(self):
        self.client(A, "alice").pull("reg.test", "team-a/secret", "1")
        layer = self.secret[1][1]
        self.assertTrue(self.stored(layer))
        for user in (None, "bob"):
            st, _, body = self.client(B, user).get("reg.test", f"/v2/library/pub/blobs/{layer}")
            self.assertEqual(st, 404, user)
            self.assertNotIn(self.secret_layer[:20], body)

    # ------------------------------------------------------------ sharing and freshness

    def test_public_image_shared_across_wires(self):
        self.assertEqual(self.client(A).pull("reg.test", "library/pub", "1")[0], 200)
        self.reg.reset_counts()
        st, blobs = self.client(B).pull("reg.test", "library/pub", "1")
        self.assertEqual(st, 200)
        self.assertEqual(len(blobs), 3)
        self.assertEqual((self.reg.counts["blob_get"], self.reg.counts["cdn_get"]), (0, 0))

    def test_tag_moved_upstream_returns_new_content(self):
        self.client(A).pull("reg.test", "library/pub", "1")
        new_layer = b"moved tag content " * 300
        d, layers, _ = self.reg.push_image("library/pub", "1", [new_layer])
        st, blobs = self.client(A).pull("reg.test", "library/pub", "1")
        self.assertEqual(st, 200)
        self.assertEqual(blobs[layers[0]], new_layer)
        st, hd, _ = self.client(A).get("reg.test", "/v2/library/pub/manifests/1")
        self.assertEqual(hd["docker-content-digest"], d)

    def test_corrupt_upstream_blob_is_not_stored(self):
        layer = self.pub[1][1]
        self.reg.corrupt.add(layer)
        with self.assertRaises((http.client.IncompleteRead, ConnectionError)):
            self.client(A).get("reg.test", f"/v2/library/pub/blobs/{layer}", accept="*/*")
        self.assertFalse(self.stored(layer))
        self.assertEqual(os.listdir(os.path.join(self.store.name, "blobs", "tmp")), [])
        self.reg.corrupt.clear()
        st, _, body = self.client(A).get("reg.test", f"/v2/library/pub/blobs/{layer}", accept="*/*")
        self.assertEqual(st, 200)
        self.assertTrue(self.stored(layer))

    def test_authorization_not_forwarded_to_cdn(self):
        self.assertEqual(self.client(A, "alice").pull("reg.test", "team-a/secret", "1")[0], 200)
        self.assertGreater(self.reg.counts["cdn_get"], 0)
        self.assertEqual(self.reg.counts["cdn_auth_seen"], 0)

    def test_token_endpoint_passes_through_uncached(self):
        c = self.client(A, "alice")
        for _ in range(2):
            st, _, _ = c.raw("reg.test", "GET", "/token?service=reg.test&scope=repository:team-a/secret:pull",
                             {"Authorization": c.basic()})
            self.assertEqual(st, 200)
        self.assertEqual(self.reg.counts["token"], 2)
        self.assertEqual(self.srv.store.index, {})

    # ------------------------------------------------------------ auth_ttl (remembered authorization)

    def test_auth_ttl_skips_the_head_for_a_known_repo_and_digest(self):
        self.srv.auth_ttl = 60
        self.assertEqual(self.client(A).pull("reg.test", "library/pub", "1")[0], 200)
        self.reg.reset_counts()
        st, _ = self.client(B).pull("reg.test", "library/pub", "1")
        self.assertEqual(st, 200)
        self.assertEqual((self.reg.counts["blob_head"], self.reg.counts["cdn_get"]), (0, 0))
        self.assertEqual(self.srv.counters.get("authz_remembered"), 3)

    def test_auth_ttl_still_checks_a_private_digest_under_a_public_repo(self):
        self.srv.auth_ttl = 60
        self.client(A, "alice").pull("reg.test", "team-a/secret", "1")
        layer = self.secret[1][1]
        b = self.client(B)
        self.assertEqual(b.pull("reg.test", "library/pub", "1")[0], 200)   # B is authorized for library/pub
        st, _, body = b.get("reg.test", f"/v2/library/pub/blobs/{layer}")
        self.assertEqual(st, 404)
        self.assertNotIn(self.secret_layer[:20], body)
        st, _, _ = b.get("reg.test", f"/v2/team-a/secret/blobs/{layer}")
        self.assertEqual(st, 401)

    def test_links_survive_restart(self):
        self.client(A).pull("reg.test", "library/pub", "1")
        n = len(self.srv.links)
        self.srv.shutdown()
        self.srv.server_close()
        self.start_cache()
        self.assertEqual(len(self.srv.links), n)

    # ------------------------------------------------------------ wires and TLS

    def test_registry_not_allowed_for_wire_is_refused(self):
        st, _, _ = self.client(B).raw("other.test", "GET", "/v2/")
        self.assertEqual(st, 403)
        st, _, _ = self.client(A).raw("other.test", "GET", "/v2/")
        self.assertEqual(st, 401)   # allowed for wire a: the upstream's challenge comes back

    def test_unknown_source_is_refused(self):
        st, _, _ = self.client(STRANGER).raw("reg.test", "GET", "/v2/")
        self.assertEqual(st, 403)

    def test_unknown_server_name_fails_tls(self):
        with self.assertRaises(ssl.SSLError):
            self.client(A).raw("evil.test", "GET", "/v2/")

    def test_host_must_match_server_name(self):
        c = self.client(A)
        conn = __import__("regclient").Conn("127.0.0.1", self.port, "reg.test", c.ctx, A)
        conn.request("GET", "/v2/", headers={"Host": "other.test"})
        self.assertEqual(conn.getresponse().status, 421)

    def test_non_canonical_paths_are_refused(self):
        self.client(A, "alice").pull("reg.test", "team-a/secret", "1")
        layer = self.secret[1][1]
        self.reg.clean_paths = True
        for path in (f"/v2//team-a/secret/blobs/{layer}", f"/v2/./team-a/secret/blobs/{layer}",
                     f"/v2/team-a/../team-a/secret/blobs/{layer}", f"/v2/team-a%2fsecret/blobs/{layer}",
                     f"/v2/Team-A/secret/blobs/{layer}"):
            st, _, body = self.client(B).raw("reg.test", "GET", path)
            self.assertEqual(st, 400, path)
            self.assertNotIn(self.secret_layer[:20], body)

    def test_same_host_redirect_is_not_authorization(self):
        """An upstream that redirects within itself before it checks auth must not unlock a
        stored blob: only a redirect to another host (a CDN) counts as yes."""
        self.client(A, "alice").pull("reg.test", "team-a/secret", "1")
        layer = self.secret[1][1]
        self.assertTrue(self.stored(layer))
        self.reg.redirect_before_auth = True
        st, _, body = self.client(B).raw("reg.test", "GET", f"/v2/team-a/secret/blobs/{layer}")
        self.assertEqual(st, 403)
        self.assertNotIn(self.secret_layer[:20], body)

    # ------------------------------------------------------------ eviction

    def big_get(self, i, src=A):
        d = mockreg.sha(self.big[i])
        st, _, body = self.client(src).get("reg.test", f"/v2/library/big/blobs/{d}", accept="*/*")
        self.assertEqual((st, body == self.big[i]), (200, True))
        return d

    def test_eviction_lru_under_cap(self):
        self.srv.store.cap = int(2.5 * (1 << 20))
        d0 = self.big_get(0)
        time.sleep(0.02)
        d1 = self.big_get(1)
        time.sleep(0.02)
        self.big_get(0)                # served again: now d1 is the least recently served
        time.sleep(0.02)
        d2 = self.big_get(2)
        self.assertTrue(self.stored(d0))
        self.assertFalse(self.stored(d1))
        self.assertTrue(self.stored(d2))
        self.assertLessEqual(self.srv.store.total(), self.srv.store.cap)

    def test_eviction_skips_a_blob_being_served(self):
        self.srv.store.cap = int(2.5 * (1 << 20))
        d0 = self.big_get(0)
        time.sleep(0.02)
        self.srv.serve_gate = threading.Event()   # the serve of d0 stops after its first chunk
        result = {}
        t = threading.Thread(target=lambda: result.setdefault("r", self.client(B).get(
            "reg.test", f"/v2/library/big/blobs/{d0}", accept="*/*")))
        t.start()
        for _ in range(500):
            if d0.split(":")[1] in self.srv.store.busy:
                break
            time.sleep(0.01)
        self.assertIn(d0.split(":")[1], self.srv.store.busy)
        d1 = self.big_get(1)           # misses do not wait on the gate; only store reads do
        d2 = self.big_get(2)           # over the cap: d0 is the oldest but in flight
        self.assertTrue(self.stored(d0))
        self.assertFalse(self.stored(d1))
        self.srv.serve_gate.set()
        t.join()
        self.assertEqual(result["r"][2], self.big[0])
        self.assertTrue(self.stored(d2))

    def test_store_survives_restart(self):
        self.client(A).pull("reg.test", "library/pub", "1")
        n = len(self.srv.store.index)
        self.srv.shutdown()
        self.srv.server_close()
        self.start_cache()
        self.assertEqual(len(self.srv.store.index), n)
        self.reg.reset_counts()
        self.assertEqual(self.client(B).pull("reg.test", "library/pub", "1")[0], 200)
        self.assertEqual(self.reg.counts["cdn_get"], 0)

    def test_range_on_a_hit(self):
        d = self.big_get(0)
        c = self.client(A)
        c.get("reg.test", "/v2/library/big/manifests/1")   # obtain a token for the repo
        tok = c.tokens[("reg.test", "library/big")]
        st, hd, body = c.raw("reg.test", "GET", f"/v2/library/big/blobs/{d}",
                             {"Authorization": tok, "Range": "bytes=10-19"})
        self.assertEqual((st, body), (206, self.big[0][10:20]))


if __name__ == "__main__":
    unittest.main()
