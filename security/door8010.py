#!/usr/bin/python3
""":8010 door for the pinned Basalt (:8011). Same contract vLLM had on :8010: 0.0.0.0, any/no key,
model names inkling2-mini or qwen3.8-flash-next. Rewrites model -> inkling2-mini, injects Basalt's key,
streams the reply through unchanged.

Optimized 2026-11-27:
- Thread-local HTTP/1.1 keep-alive connection to :8011 (auto-reconnect on drop).
- Fast-path model rewrite: avoids full json.loads/json.dumps on 100K-262K prompts that already target inkling2-mini.
- Lightweight metadata logging (no per-message json.dumps re-serialization).
"""
import http.client, os, http.server, itertools, json, logging, logging.handlers, re, socketserver, threading, time

UP = ("127.0.0.1", 8011)
_KEY_PATH = os.environ.get("BASALT_API_KEY_FILE") or (
    os.path.expanduser("~/model-tests/basalt-inkling-20261121/.api_key")
    if os.path.exists(os.path.expanduser("~/model-tests/basalt-inkling-20261121/.api_key"))
    else os.path.expanduser("~/basalt/.api_key")
)
KEY = open(_KEY_PATH).read().strip()
ALIAS = "inkling2-mini"
ALIAS_BYTES = ALIAS.encode("utf-8")
# Anchored strictly to the first top-level JSON key so strings inside "messages" can never be matched or mutated.
TOP_MODEL_RE = re.compile(rb'^\s*\{\s*"model"\s*:\s*"([^"\\]*)"')
STREAM_RE = re.compile(rb'"stream"\s*:\s*(true|false)')
MAXTOK_RE = re.compile(rb'"(?:max_completion_tokens|max_tokens)"\s*:\s*(\d+)')
_META_SCAN_EDGE_BYTES = 4096


def _read_chunked(rfile):
    chunks = []
    while True:
        line = rfile.readline()
        if not line:
            break
        size_str = line.split(b";", 1)[0].strip()
        if not size_str:
            continue
        size = int(size_str, 16)
        if size == 0:
            while True:
                trailer = rfile.readline()
                if not trailer or trailer in (b"\r\n", b"\n"):
                    break
            break
        chunks.append(rfile.read(size))
        rfile.readline()
    return b"".join(chunks)


def _rewrite_model_and_meta(body: bytes):
    """Safely inspect top-level model/max_tokens/stream and rewrite top-level model -> ALIAS.
    Fast-paths requests where top-level "model" is the first JSON key (zero-copy when already ALIAS),
    and falls back to exact json.loads otherwise so prompt text is never mutated.
    """
    if not body:
        return body, ""
    m = TOP_MODEL_RE.match(body)
    if m:
        orig_model = m.group(1)
        # Scan only the leading/trailing edges to avoid O(MB) regex scans on 100K-262K prompts.
        scan_slice = body if len(body) <= _META_SCAN_EDGE_BYTES * 2 else (
            body[:_META_SCAN_EDGE_BYTES] + b"\n" + body[-_META_SCAN_EDGE_BYTES:]
        )
        st = STREAM_RE.search(scan_slice)
        mt = MAXTOK_RE.search(scan_slice)
        meta = " model=%s max_tokens=%s stream=%s" % (
            orig_model.decode("utf-8", "replace"),
            mt.group(1).decode() if mt else "None",
            "True" if (st and st.group(1) == b"true") else "False",
        )
        if orig_model != ALIAS_BYTES:
            start, end = m.span(1)
            body = body[:start] + ALIAS_BYTES + body[end:]
        return body, meta
    try:
        j = json.loads(body)
        if isinstance(j, dict) and "model" in j:
            orig_model = j.get("model")
            meta = " model=%s max_tokens=%s stream=%s" % (
                orig_model,
                j.get("max_tokens") or j.get("max_completion_tokens"),
                bool(j.get("stream")),
            )
            if orig_model != ALIAS:
                j["model"] = ALIAS
                body = json.dumps(j).encode("utf-8")
            return body, meta
    except Exception:
        pass
    return body, ""

LOG = logging.getLogger("door")
_LOG_PATH = os.environ.get("BASALT_DOOR_LOG") or (
    os.path.expanduser("~/model-tests/basalt-inkling-20261121/door-requests.log")
    if os.path.isdir(os.path.expanduser("~/model-tests/basalt-inkling-20261121"))
    else os.path.expanduser("~/basalt/door-requests.log")
)
_h = logging.handlers.RotatingFileHandler(_LOG_PATH,
                                          maxBytes=20_000_000, backupCount=5)
_h.setFormatter(logging.Formatter("%(asctime)s %(message)s"))
LOG.addHandler(_h); LOG.setLevel(logging.INFO)
_SEQ = itertools.count(1)
HOP = {"connection", "keep-alive", "transfer-encoding", "te", "trailer", "upgrade", "proxy-authorization", "proxy-connection"}
_TLS = threading.local()


def _get_conn():
    c = getattr(_TLS, "conn", None)
    if c is None:
        c = http.client.HTTPConnection(*UP, timeout=900)
        _TLS.conn = c
    return c


def _reset_conn():
    c = getattr(_TLS, "conn", None)
    if c is not None:
        try:
            c.close()
        except Exception:
            pass
    _TLS.conn = None


class H(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *a):
        pass

    def _models(self):
        b = json.dumps({"object": "list", "data": [
            {"id": m, "object": "model", "owned_by": "basalt", "max_model_len": 262144} for m in (ALIAS, "qwen3.8-flash-next")]}).encode()
        self.send_response(200); self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(b))); self.end_headers(); self.wfile.write(b)

    def _fwd(self, method):
        path = self.path.split("?")[0]
        if method == "GET" and path in ("/v1/models", "/models"):
            return self._models()
        req_path = "/v1/models" if (method == "GET" and path == "/health") else self.path
        body = None
        rid, t0, meta = next(_SEQ), time.time(), ""
        te = (self.headers.get("Transfer-Encoding") or "").lower()
        if "chunked" in te:
            body = _read_chunked(self.rfile)
            n = len(body)
        else:
            n = int(self.headers.get("Content-Length") or 0)
            if n:
                body = self.rfile.read(n)
        if body:
            body, meta = _rewrite_model_and_meta(body)
        if path != "/v1/models":
            LOG.info("START id=%d client=%s %s %s bytes=%d%s ua=%r", rid, self.client_address[0], method, path, n, meta,
                     (self.headers.get("User-Agent") or "")[:80])
        peer_ip = self.client_address[0]
        is_loopback = peer_ip in ("127.0.0.1", "::1", "::ffff:127.0.0.1")
        hd = {
            k: v for k, v in self.headers.items()
            if k.lower() not in HOP | {"host", "content-length", "authorization", "x-api-key"}
            and (is_loopback or not k.lower().startswith("x-basalt-"))
        }
        # Strip ALL X-Basalt-* headers (including X-Basalt-Kernel-Token) for non-loopback
        # peers so LAN/fleet callers remain locked out of Tier 1 TIR, matching verify_tier1_auth.
        if not is_loopback:
            hd["X-Forwarded-For"] = peer_ip
        hd["Authorization"] = "Bearer " + KEY
        hd["Connection"] = "keep-alive"
        if body is not None:
            hd["Content-Length"] = str(len(body))
        r = None
        last_err = None
        for attempt in range(2):
            try:
                c = _get_conn()
                c.request(method, req_path, body=body, headers=hd)
                r = c.getresponse()
                break
            except Exception as e:
                last_err = e
                _reset_conn()
        if r is None:
            b = json.dumps({"error": {"message": f"basalt upstream unavailable: {last_err}", "type": "upstream_error"}}).encode()
            LOG.info("END id=%d status=503 secs=%.1f upstream_error=%r", rid, time.time() - t0, str(last_err)[:120])
            self.send_response(503); self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(b))); self.end_headers(); self.wfile.write(b); return
        self.send_response(r.status)
        resp_close = False
        for k, v in r.getheaders():
            kl = k.lower()
            if kl == "connection" and "close" in v.lower():
                resp_close = True
            if kl not in HOP | {"content-length"}:
                self.send_header(k, v)
        self.send_header("Transfer-Encoding", "chunked"); self.end_headers()
        out = 0
        try:
            while True:
                chunk = r.read1(65536)
                if not chunk:
                    break
                self.wfile.write(b"%x\r\n%s\r\n" % (len(chunk), chunk)); self.wfile.flush()
            self.wfile.write(b"0\r\n\r\n"); self.wfile.flush()
        except (BrokenPipeError, ConnectionResetError):
            out = -1
            _reset_conn()
        finally:
            if resp_close or r.will_close:
                _reset_conn()
        if path != "/v1/models":
            LOG.info("END id=%d status=%d secs=%.1f%s", rid, r.status, time.time() - t0, " client_gone" if out == -1 else "")

    def do_GET(self): self._fwd("GET")
    def do_POST(self): self._fwd("POST")
    def do_DELETE(self): self._fwd("DELETE")


class S(socketserver.ThreadingMixIn, http.server.HTTPServer):
    daemon_threads = True
    allow_reuse_address = True
    request_queue_size = 128


if __name__ == "__main__":
    S(("0.0.0.0", 8010), H).serve_forever()
