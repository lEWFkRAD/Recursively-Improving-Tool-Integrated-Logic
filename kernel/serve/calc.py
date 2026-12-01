"""Sandboxed Level 3 Tool-Integrated Reasoning (TIR) engine for Basalt.

Provides a persistent per-request sandboxed Python REPL (`CalcSession`) with:
  - #5 Self-testing code sandbox (classes, `@dataclass`, `assert` suites, pure-stdlib modules)
  - #3 Exact symbolic math (`sympy` lazy-imported on demand) + in-memory SQLite (`mem_db`, `mem_sql`)
  - #2 Authoritative local US Federal Tax & GAAP lookup (`tax_lookup(topic)`, <1ms, zero network)
  - Strict security: AST allowlist blocking dunders/file/network/exec escapes, isolated `python3 -I -S`
    child with `RLIMIT_FSIZE=0` (zero file writes), `RLIMIT_AS=512 MiB`, `RLIMIT_CPU=15s`, and hard per-call timeout.
"""
from __future__ import annotations

import ast
import copy
import json
import os
import re
import select
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

CALC_OPEN = "<calc>"
CALC_CLOSE = "</calc>"
CALC_RESULT_OPEN = "<calc_result>"
CALC_RESULT_CLOSE = "</calc_result>"
INTERNAL_CALC_NAMES = frozenset({"python_calc", "calc", "tax_lookup"})

CALC_TOOL_SPEC = {
    "name": "python_calc",
    "description": (
        "Persistent sandboxed pure-Python REPL (variables, functions, and classes persist across calls in this turn; "
        "final expression auto-prints). Pre-loaded globals (call directly, do NOT import): math, cmath, sqrt, isqrt, "
        "gcd, lcm, comb, perm, factorial, Decimal, Fraction, statistics, itertools, collections, dataclasses, csv, "
        "date, timedelta, mem_db(), mem_sql(sql, tables), ctx_grep(pattern), ctx_lines(start, end), ctx_info(); "
        "`import sympy` for exact symbolic algebra/equations. "
        "Use ONLY for pure math, pasted text/ledger queries, or in-memory assert tests — NO filesystem/OS (`os`, "
        "`sys`, `open`, `subprocess`), NO image/third-party libs (`PIL`, `cv2`, `numpy`), and NO network."
    ),
    "parameters": {
        "type": "object",
        "properties": {
            "code": {
                "type": "string",
                "description": "Python snippet to execute in the persistent sandbox.",
            }
        },
        "required": ["code"],
    },
}

TAX_LOOKUP_TOOL_SPEC = {
    "name": "tax_lookup",
    "description": (
        "Instant (<1ms) authoritative US Federal Tax & US GAAP rule/table lookup. Always call this before "
        "computing IRS §1031 like-kind exchanges, S-Corp §1367 basis ordering, MACRS depreciation tables, "
        "2026 brackets/AMT, §453/§1245 installment recapture, §199A QBI, §1091 wash sales, ASC 842/606, or filing deadlines."
    ),
    "parameters": {
        "type": "object",
        "properties": {
            "topic": {
                "type": "string",
                "description": "Topic key: '1031', 'scorp_basis', 'macrs', 'brackets_2026', 'amt_2026', 'sec453', 'wash_sale', 'qbi', 'asc842', 'asc606', 'deadlines', or 'list'.",
            }
        },
        "required": ["topic"],
    },
}

MAX_CODE_CHARS = 16384
MAX_OUTPUT_CHARS = 2048
DEFAULT_TIMEOUT_S = 2.5
DEFAULT_MAX_CALLS = 8

ALLOWED_MODULES = frozenset({
    "bisect",
    "calendar",
    "cmath",
    "collections",
    "copy",
    "csv",
    "dataclasses",
    "datetime",
    "decimal",
    "enum",
    "fractions",
    "functools",
    "heapq",
    "io",
    "itertools",
    "json",
    "math",
    "mpmath",
    "operator",
    "random",
    "re",
    "statistics",
    "string",
    "sympy",
    "typing",
})

# Additional stdlib modules allowed ONLY inside authenticated Tier 1 local read-only sandboxes.
TIER1_RO_EXTRA_MODULES = frozenset({
    "base64",
    "difflib",
    "fnmatch",
    "hashlib",
    "pathlib",
    "pprint",
    "textwrap",
    "time",
    "tomllib",
})

_TIER1_MUTATING_ATTRS = frozenset({
    "write_text",
    "write_bytes",
    "unlink",
    "rmdir",
    "mkdir",
    "rename",
    "replace",
    "chmod",
    "chown",
    "touch",
    "symlink_to",
    "hardlink_to",
    "rmtree",
    "system",
    "popen",
})

BLOCKED_NAMES = frozenset({
    "__import__",
    "breakpoint",
    "compile",
    "delattr",
    "dir",
    "eval",
    "exec",
    "getattr",
    "globals",
    "help",
    "input",
    "locals",
    "memoryview",
    "object",
    "open",
    "setattr",
    "super",
    "type",
    "vars",
})

CALC_HINT = (
    "Mid-thought Python calculator: while thinking, write <calc>code</calc> to run persistent sandboxed Python "
    "(math/Decimal/Fraction/sympy/mem_sql/tax_lookup available; classes & assert tests supported; "
    "variables persist across calls; final expression auto-prints)."
)

_CALC_RE = re.compile(r"<calc>(.*?)</calc>", re.DOTALL)
_FENCE_RE = re.compile(r"^\s*```(?:\w+)?\s*\n(.*?)\n```\s*$", re.DOTALL)

_BASALT_ROOT = str(Path(__file__).resolve().parent.parent)
_EXTRA_SYMPY_SITE = "/home/user/vllm-env/lib/python3.12/site-packages"

# Persistent per-request REPL worker executed inside `python3 -I -S` with minimal env.
_PERSISTENT_WORKER = r"""
import base64, bisect, calendar, cmath, collections, contextlib, copy, csv, dataclasses, datetime, decimal
import difflib, enum, fnmatch, fractions, functools, hashlib, heapq, importlib, io, itertools, json, math
import operator, os, posixpath as _posixpath, pprint, random, re
import resource, socket as _priv_socket, sqlite3, statistics, string, sys, textwrap, time, tomllib, types as _types, typing

_BASALT_ROOT = os.environ.get("CALC_BASALT_ROOT", "")
_SYMPY_SITE = os.environ.get("CALC_SYMPY_SITE", "")
_TIR_WORKER_SOCK = os.environ.get("CALC_TIR_WORKER_SOCK", "")
_TIR_CWD = os.environ.get("CALC_TIR_CWD", "")
if _BASALT_ROOT and _BASALT_ROOT not in sys.path:
    sys.path.insert(0, _BASALT_ROOT)
from serve.tax_lookup import tax_lookup as _tax_lookup

# Remove basalt root after loading tax_lookup so user snippets cannot import arbitrary serve.* modules.
if _BASALT_ROOT in sys.path:
    sys.path.remove(_BASALT_ROOT)

try:
    resource.setrlimit(resource.RLIMIT_CPU, (15, 15))
except Exception:
    pass
try:
    resource.setrlimit(resource.RLIMIT_FSIZE, (0, 0))
except Exception:
    pass
try:
    resource.setrlimit(resource.RLIMIT_AS, (512 * 1024 * 1024, 512 * 1024 * 1024))
except Exception:
    pass

_ALLOWED_STD = {
    "bisect": bisect,
    "calendar": calendar,
    "cmath": cmath,
    "collections": collections,
    "copy": copy,
    "csv": csv,
    "dataclasses": dataclasses,
    "datetime": datetime,
    "decimal": decimal,
    "enum": enum,
    "fractions": fractions,
    "functools": functools,
    "heapq": heapq,
    "io": io,
    "itertools": itertools,
    "json": json,
    "math": math,
    "operator": operator,
    "random": random,
    "re": re,
    "statistics": statistics,
    "string": string,
    "typing": typing,
}
_LAZY_MATH = {"sympy", "mpmath"}
_REAL_IMPORT = __import__

def _safe_import(name, globals=None, locals=None, fromlist=(), level=0):
    if level != 0:
        raise ImportError("relative imports are not allowed")
    root = name.split(".")[0]
    if root in _ALLOWED_STD:
        return _ALLOWED_STD[root]
    if root in _LAZY_MATH:
        if _SYMPY_SITE and _SYMPY_SITE not in sys.path and os.path.isdir(_SYMPY_SITE):
            sys.path.append(_SYMPY_SITE)
            importlib.invalidate_caches()
        return _REAL_IMPORT(name, globals, locals, fromlist, 0)
    raise ImportError(f"module {name!r} is not allowed in calc sandbox")

def _mem_db():
    return sqlite3.connect(":memory:")

_PROMPT_STATE = {"text": "", "lines": []}

def _ctx_info():
    txt = _PROMPT_STATE["text"]
    return {"chars": len(txt), "lines": len(_PROMPT_STATE["lines"])}

def _ctx_lines(start=1, end=80):
    lines = _PROMPT_STATE["lines"]
    if not lines:
        return ""
    s = max(1, int(start))
    e = min(len(lines), max(s, min(int(end), s + 199)))
    return "\n".join(f"{i}: {lines[i - 1]}" for i in range(s, e + 1))

def _ctx_grep(pattern, max_hits=40, ignore_case=False):
    lines = _PROMPT_STATE["lines"]
    if not lines or not pattern:
        return []
    flags = re.IGNORECASE if ignore_case else 0
    rx = re.compile(str(pattern), flags)
    hits = []
    cap = max(1, min(100, int(max_hits)))
    for idx, ln in enumerate(lines, 1):
        if rx.search(ln):
            hits.append((idx, ln[:240]))
            if len(hits) >= cap:
                break
    return hits

def _make_ws_helpers(sock_path, default_cwd):
    _conn = {"sock": None, "rfile": None}

    def _close_conn():
        for k in ("rfile", "sock"):
            obj = _conn.get(k)
            if obj is not None:
                try:
                    obj.close()
                except Exception:
                    pass
                _conn[k] = None

    def _ensure_conn():
        if _conn["sock"] is None:
            s = _priv_socket.socket(_priv_socket.AF_UNIX, _priv_socket.SOCK_STREAM)
            s.settimeout(2.5)
            s.connect(sock_path)
            _conn["sock"] = s
            _conn["rfile"] = s.makefile("rb")
        return _conn["sock"], _conn["rfile"]

    def _rpc(method, params):
        payload = (json.dumps({"method": method, "params": params}, ensure_ascii=False) + "\n").encode("utf-8")
        last_err = None
        for _ in range(2):
            try:
                s, rf = _ensure_conn()
                s.sendall(payload)
                line = rf.readline(512 * 1024)
                if not line:
                    _close_conn()
                    continue
                resp = json.loads(line.decode("utf-8", errors="replace"))
                if not resp.get("ok"):
                    raise PermissionError(resp.get("error") or "workspace request denied")
                return str(resp.get("output") or "")
            except PermissionError:
                raise
            except Exception as e:
                last_err = e
                _close_conn()
        raise PermissionError(f"workspace RPC failed: {last_err}")

    def ws_read(path, max_bytes=262144):
        return _rpc("ws_read", {"path": str(path), "cwd": default_cwd, "max_bytes": int(max_bytes)})

    def ws_ls(path="."):
        return _rpc("fs_inspect", {"op": "ls", "path": str(path), "cwd": default_cwd})

    def ws_rg(pattern, path=".", ignore_case=False):
        return _rpc("fs_inspect", {"op": "rg", "pattern": str(pattern), "path": str(path), "cwd": default_cwd, "ignore_case": bool(ignore_case)})

    def ws_json(path):
        return json.loads(ws_read(path))

    def ws_csv(path, max_rows=500):
        txt = ws_read(path)
        reader = csv.DictReader(io.StringIO(txt))
        out = []
        cap = max(1, min(2000, int(max_rows)))
        for idx, row in enumerate(reader):
            if idx >= cap:
                break
            out.append(dict(row))
        return out

    def ws_sqlite(db_path, sql, params=None, max_rows=200):
        raw = _rpc("ws_sqlite", {
            "path": str(db_path),
            "cwd": default_cwd,
            "sql": str(sql),
            "params": list(params) if params is not None else [],
            "max_rows": max(1, min(200, int(max_rows))),
        })
        return json.loads(raw)

    def ws_open(path, mode="r", encoding="utf-8", errors="replace", **kwargs):
        m = str(mode or "r").strip()
        if any(ch in m for ch in ("w", "a", "x", "+")) or m not in ("r", "rt", "tr", "rb", "br"):
            raise PermissionError(f"read-only TIR sandbox: open mode {mode!r} is not allowed")
        txt = ws_read(str(path))
        if "b" in m:
            return io.BytesIO(txt.encode(encoding or "utf-8", errors=errors or "replace"))
        return io.StringIO(txt)

    class _RoPath:
        def __init__(self, *parts):
            p = _posixpath.join(*(str(x) for x in parts)) if parts else "."
            self._p = p

        def __str__(self):
            return self._p

        def __repr__(self):
            return f"Path({self._p!r})"

        def __truediv__(self, other):
            return _RoPath(_posixpath.join(self._p, str(other)))

        def __eq__(self, other):
            if isinstance(other, _RoPath):
                return self._p == other._p
            return NotImplemented

        def __lt__(self, other):
            if isinstance(other, _RoPath):
                return self._p < other._p
            return NotImplemented

        def __le__(self, other):
            if isinstance(other, _RoPath):
                return self._p <= other._p
            return NotImplemented

        def __gt__(self, other):
            if isinstance(other, _RoPath):
                return self._p > other._p
            return NotImplemented

        def __ge__(self, other):
            if isinstance(other, _RoPath):
                return self._p >= other._p
            return NotImplemented

        def __fspath__(self):
            return self._p

        def __hash__(self):
            return hash(self._p)

        def is_absolute(self):
            return _posixpath.isabs(self._p)

        def resolve(self):
            if _posixpath.isabs(self._p):
                return _RoPath(_posixpath.normpath(self._p))
            return _RoPath(_posixpath.normpath(_posixpath.join(default_cwd, self._p)))

        def relative_to(self, other):
            base = _posixpath.normpath(str(other)).rstrip("/")
            cur = _posixpath.normpath(self._p)
            if cur == base:
                return _RoPath(".")
            prefix = base + "/"
            if cur.startswith(prefix):
                return _RoPath(cur[len(prefix):])
            raise ValueError(f"{self._p!r} is not in the subpath of {base!r}")

        def with_name(self, name):
            if not name or "/" in name:
                raise ValueError(f"invalid name {name!r}")
            return self.parent / name

        def with_suffix(self, suffix):
            if suffix and not suffix.startswith("."):
                raise ValueError(f"invalid suffix {suffix!r}")
            return self.parent / (self.stem + suffix)

        def stat(self):
            info = self._stat_info()
            if not info.get("exists"):
                raise FileNotFoundError(self._p)
            class _RoStat:
                def __init__(self, sz):
                    self.st_size = int(sz or 0)
            return _RoStat(info.get("size", 0))

        def iterdir(self):
            raw = _rpc("fs_inspect", {"op": "ls", "path": self._p, "cwd": default_cwd})
            out = []
            for ln in raw.splitlines()[1:]:
                s = ln.strip()
                if not s or s.startswith("(") or s.startswith("..."):
                    continue
                parts = s.split(None, 1)
                if len(parts) == 2:
                    name = parts[1].rstrip("/@")
                    out.append(self / name)
            return out

        @property
        def name(self):
            return _posixpath.basename(self._p.rstrip("/"))

        @property
        def stem(self):
            n = self.name
            i = n.rfind(".")
            return n[:i] if i > 0 else n

        @property
        def suffix(self):
            n = self.name
            i = n.rfind(".")
            return n[i:] if i > 0 else ""

        @property
        def parent(self):
            return _RoPath(_posixpath.dirname(self._p.rstrip("/")) or ".")

        @property
        def parts(self):
            return tuple(x for x in self._p.split("/") if x)

        def as_posix(self):
            return self._p

        def _stat_info(self):
            try:
                return json.loads(_rpc("ws_stat", {"path": self._p, "cwd": default_cwd}))
            except Exception:
                return {"exists": False, "is_file": False, "is_dir": False, "size": 0}

        def exists(self):
            return bool(self._stat_info().get("exists"))

        def is_file(self):
            return bool(self._stat_info().get("is_file"))

        def is_dir(self):
            return bool(self._stat_info().get("is_dir"))

        def read_text(self, encoding="utf-8", errors="replace"):
            return ws_read(self._p)

        def read_bytes(self):
            return ws_read(self._p).encode("utf-8", errors="replace")

        def open(self, mode="r", encoding="utf-8", errors="replace"):
            return ws_open(self._p, mode=mode, encoding=encoding, errors=errors)

        def glob(self, pattern):
            pat = str(pattern)
            depth = 12 if "**" in pat else 0
            if "**/" in pat:
                pat = pat.split("**/")[-1] or "*"
            raw = _rpc("fs_inspect", {"op": "find", "path": self._p, "glob": pat, "cwd": default_cwd, "max_depth": depth})
            hits = []
            for ln in raw.splitlines()[1:]:
                s = ln.strip()
                if s and not s.startswith("(") and not s.startswith("..."):
                    hits.append(self / s)
            return hits

        def rglob(self, pattern):
            pat = str(pattern)
            if "**/" in pat:
                pat = pat.split("**/")[-1] or "*"
            raw = _rpc("fs_inspect", {"op": "find", "path": self._p, "glob": pat, "cwd": default_cwd, "max_depth": 12})
            hits = []
            for ln in raw.splitlines()[1:]:
                s = ln.strip()
                if s and not s.startswith("(") and not s.startswith("..."):
                    hits.append(self / s)
            return hits

    return ws_read, ws_ls, ws_rg, ws_json, ws_csv, ws_sqlite, ws_open, _RoPath

def _mem_sql(sql, tables=None):
    con = sqlite3.connect(":memory:")
    try:
        cur = con.cursor()
        if isinstance(tables, dict):
            for tname, rows in tables.items():
                if not re.match(r"^[A-Za-z_][A-Za-z0-9_]*$", str(tname)):
                    raise ValueError(f"invalid table name: {tname!r}")
                rows = list(rows or [])
                if not rows:
                    continue
                if isinstance(rows[0], dict):
                    cols = [str(c) for c in rows[0].keys()]
                    for c in cols:
                        if not re.match(r"^[A-Za-z_][A-Za-z0-9_]*$", c):
                            raise ValueError(f"invalid column name: {c!r}")
                    col_defs = ", ".join(f'"{c}"' for c in cols)
                    cur.execute(f'CREATE TABLE "{tname}" ({col_defs})')
                    qs = ", ".join("?" for _ in cols)
                    cur.executemany(
                        f'INSERT INTO "{tname}" ({col_defs}) VALUES ({qs})',
                        [[r.get(c) for c in cols] for r in rows],
                    )
        cur.execute(sql)
        return cur.fetchall()
    finally:
        con.close()

_SAFE_BUILTINS = {
    "abs": abs,
    "all": all,
    "any": any,
    "bin": bin,
    "bool": bool,
    "bytes": bytes,
    "callable": callable,
    "chr": chr,
    "classmethod": classmethod,
    "complex": complex,
    "dict": dict,
    "divmod": divmod,
    "enumerate": enumerate,
    "filter": filter,
    "float": float,
    "format": format,
    "frozenset": frozenset,
    "hasattr": hasattr,
    "hash": hash,
    "hex": hex,
    "id": id,
    "int": int,
    "isinstance": isinstance,
    "issubclass": issubclass,
    "iter": iter,
    "len": len,
    "list": list,
    "map": map,
    "max": max,
    "min": min,
    "next": next,
    "oct": oct,
    "ord": ord,
    "pow": pow,
    "print": print,
    "property": property,
    "range": range,
    "repr": repr,
    "reversed": reversed,
    "round": round,
    "set": set,
    "slice": slice,
    "sorted": sorted,
    "staticmethod": staticmethod,
    "str": str,
    "sum": sum,
    "tuple": tuple,
    "zip": zip,
    "__build_class__": __build_class__,
    "__import__": _safe_import,
    "ArithmeticError": ArithmeticError,
    "AssertionError": AssertionError,
    "AttributeError": AttributeError,
    "Exception": Exception,
    "ImportError": ImportError,
    "IndexError": IndexError,
    "KeyError": KeyError,
    "NotImplementedError": NotImplementedError,
    "OverflowError": OverflowError,
    "RuntimeError": RuntimeError,
    "StopIteration": StopIteration,
    "TypeError": TypeError,
    "ValueError": ValueError,
    "ZeroDivisionError": ZeroDivisionError,
}

_NS = {
    "__builtins__": _SAFE_BUILTINS,
    "__name__": "__calc__",
    "tax_lookup": _tax_lookup,
    "mem_db": _mem_db,
    "mem_sql": _mem_sql,
    "ctx_info": _ctx_info,
    "ctx_lines": _ctx_lines,
    "ctx_grep": _ctx_grep,
    "Decimal": decimal.Decimal,
    "ROUND_HALF_UP": decimal.ROUND_HALF_UP,
    "ROUND_HALF_EVEN": decimal.ROUND_HALF_EVEN,
    "ROUND_DOWN": decimal.ROUND_DOWN,
    "ROUND_UP": decimal.ROUND_UP,
    "getcontext": decimal.getcontext,
    "Fraction": fractions.Fraction,
    "date": datetime.date,
    "datetime": datetime.datetime,
    "timedelta": datetime.timedelta,
    "dataclass": dataclasses.dataclass,
    "field": dataclasses.field,
    "bisect": bisect,
    "calendar": calendar,
    "cmath": cmath,
    "collections": collections,
    "Counter": collections.Counter,
    "defaultdict": collections.defaultdict,
    "deque": collections.deque,
    "copy": copy,
    "csv": csv,
    "dataclasses": dataclasses,
    "decimal": decimal,
    "enum": enum,
    "fractions": fractions,
    "functools": functools,
    "lru_cache": functools.lru_cache,
    "heapq": heapq,
    "io": io,
    "StringIO": io.StringIO,
    "itertools": itertools,
    "json": json,
    "math": math,
    "operator": operator,
    "random": random,
    "re": re,
    "statistics": statistics,
    "string": string,
    "typing": typing,
    "Any": typing.Any,
    "Dict": typing.Dict,
    "List": typing.List,
    "Optional": typing.Optional,
    "Set": typing.Set,
    "Tuple": typing.Tuple,
    # Common math functions pre-imported directly for zero-friction math expressions
    "sqrt": math.sqrt,
    "isqrt": math.isqrt,
    "gcd": math.gcd,
    "lcm": math.lcm,
    "comb": math.comb,
    "perm": math.perm,
    "factorial": math.factorial,
    "pi": math.pi,
    "e": math.e,
    "inf": math.inf,
    "sin": math.sin,
    "cos": math.cos,
    "tan": math.tan,
    "asin": math.asin,
    "acos": math.acos,
    "atan": math.atan,
    "atan2": math.atan2,
    "hypot": math.hypot,
    "log": math.log,
    "log2": math.log2,
    "log10": math.log10,
    "exp": math.exp,
    "floor": math.floor,
    "ceil": math.ceil,
    "fabs": math.fabs,
    "degrees": math.degrees,
    "radians": math.radians,
    "prod": math.prod,
    "dist": math.dist,
}

if _TIR_WORKER_SOCK:
    _ws_read, _ws_ls, _ws_rg, _ws_json, _ws_csv, _ws_sqlite, _ws_open, _RoPath = _make_ws_helpers(_TIR_WORKER_SOCK, _TIR_CWD)
    _NS["ws_read"] = _ws_read
    _NS["ws_ls"] = _ws_ls
    _NS["ws_rg"] = _ws_rg
    _NS["ws_json"] = _ws_json
    _NS["ws_csv"] = _ws_csv
    _NS["ws_sqlite"] = _ws_sqlite
    _NS["ws_open"] = _ws_open
    _NS["Path"] = _RoPath
    def _safe_type(obj):
        return type(obj)

    _SAFE_BUILTINS["open"] = _ws_open
    _SAFE_BUILTINS["type"] = _safe_type
    _SAFE_BUILTINS["PermissionError"] = PermissionError
    _SAFE_BUILTINS["FileNotFoundError"] = FileNotFoundError
    _ro_pathlib = _types.ModuleType("pathlib")
    _ro_pathlib.Path = _RoPath
    _ro_pathlib.PosixPath = _RoPath
    _ro_pathlib.PurePosixPath = _RoPath
    _ALLOWED_STD.update({
        "base64": base64,
        "difflib": difflib,
        "fnmatch": fnmatch,
        "hashlib": hashlib,
        "pathlib": _ro_pathlib,
        "pprint": pprint,
        "textwrap": textwrap,
        "time": time,
        "tomllib": tomllib,
    })

for raw_line in sys.stdin:
    raw_line = raw_line.strip()
    if not raw_line:
        continue
    try:
        req = json.loads(raw_line)
        if "prompt_text" in req and isinstance(req["prompt_text"], str):
            _PROMPT_STATE["text"] = req["prompt_text"]
            _PROMPT_STATE["lines"] = req["prompt_text"].splitlines()
        code = req.get("code", "")
    except Exception as exc:
        sys.stdout.write(json.dumps({"out": f"ERROR: bad protocol: {exc}"}) + "\n")
        sys.stdout.flush()
        continue
    buf = io.StringIO()
    try:
        compiled = compile(code, "<calc>", "exec")
        with contextlib.redirect_stdout(buf):
            exec(compiled, _NS, _NS)
        out = buf.getvalue()
    except BaseException as exc:
        out = buf.getvalue()
        if out and not out.endswith("\n"):
            out += "\n"
        out += f"ERROR: {type(exc).__name__}: {exc}"
    sys.stdout.write(json.dumps({"out": out}) + "\n")
    sys.stdout.flush()
"""


def extract_calc_block(text: str) -> str | None:
    """Return the code inside the last complete `<calc>...</calc>` block in `text`, or None."""
    matches = list(_CALC_RE.finditer(text))
    if not matches:
        return None
    return matches[-1].group(1)


def _strip_fences(code: str) -> str:
    s = code.strip()
    m = _FENCE_RE.match(s)
    return m.group(1).strip() if m else s


_PRELOADED_GLOBAL_NAMES = frozenset({
    "ctx_grep", "ctx_lines", "ctx_info", "mem_db", "mem_sql", "tax_lookup",
    "ws_read", "ws_json", "ws_csv", "ws_sqlite", "ws_ls", "ws_rg",
})
_IMAGE_LIBS = frozenset({"PIL", "Pillow", "cv2", "skimage", "matplotlib"})
_OS_LIBS = frozenset({"os", "sys", "subprocess", "shutil", "glob"})


def _blocked_import_hint(root: str, *, allow_tier1_ro: bool) -> str:
    if root in _PRELOADED_GLOBAL_NAMES:
        return " (already pre-loaded as a global — call it directly without importing)"
    if root in _IMAGE_LIBS:
        return " (python_calc has no image libraries; analyze images visually or use terminal/execute_code)"
    if root in _OS_LIBS:
        if allow_tier1_ro:
            return " (no OS/shell imports in python_calc; use ws_ls/ws_read/Path/fs_inspect or terminal)"
        return " (pure-stdlib math/data sandbox only; no filesystem or OS access)"
    return ""


def _validate_and_prepare(code: str, *, allow_tier1_ro: bool = False) -> tuple[str | None, str | None]:
    """Validate `code` against the AST sandbox allowlist and auto-print a trailing expression.
    Returns `(prepared_source, error_message)` — exactly one is non-None.
    When `allow_tier1_ro=True` (authenticated local Tier 1 ONLY), read-only `open`, `pathlib.Path`,
    and safe read-only stdlib data modules are permitted; any mutating call is rejected so Hermes handles it.
    """
    src = _strip_fences(code)
    if not src:
        return None, "ERROR: empty calc block"
    if len(src) > MAX_CODE_CHARS:
        return None, f"ERROR: code too long ({len(src)} > {MAX_CODE_CHARS} chars)"
    try:
        tree = ast.parse(src, filename="<calc>", mode="exec")
    except SyntaxError as exc:
        return None, f"ERROR: SyntaxError: {exc.msg} (line {exc.lineno})"

    allowed_mods = (ALLOWED_MODULES | TIER1_RO_EXTRA_MODULES) if allow_tier1_ro else ALLOWED_MODULES
    blocked_names = (BLOCKED_NAMES - {"open", "type"}) if allow_tier1_ro else BLOCKED_NAMES

    for node in ast.walk(tree):
        if isinstance(node, ast.Import):
            for alias in node.names:
                root = alias.name.split(".")[0]
                if root not in allowed_mods:
                    hint = _blocked_import_hint(root, allow_tier1_ro=allow_tier1_ro)
                    return None, f"ERROR: import of {alias.name!r} is not allowed{hint}"
        elif isinstance(node, ast.ImportFrom):
            root = (node.module or "").split(".")[0]
            if node.level != 0 or root not in allowed_mods:
                hint = _blocked_import_hint(root, allow_tier1_ro=allow_tier1_ro)
                return None, f"ERROR: import from {node.module!r} is not allowed{hint}"
        elif isinstance(node, ast.Attribute):
            # Allow normal private fields like `self._lots` for class self-testing,
            # while strictly blocking ALL dunder attribute escapes (`__class__`, `__globals__`, etc.).
            if node.attr.startswith("__"):
                return None, f"ERROR: attribute access {node.attr!r} is not allowed"
            if node.attr == "format_map":
                return None, "ERROR: attribute access 'format_map' is not allowed"
            if allow_tier1_ro and node.attr in _TIER1_MUTATING_ATTRS:
                return None, f"ERROR: mutating attribute {node.attr!r} is not allowed in read-only sandbox"
        elif isinstance(node, ast.Constant) and isinstance(node.value, str):
            if ".__" in node.value or "[__" in node.value:
                return None, "ERROR: dunder format/attribute traversal string is not allowed"
        elif isinstance(node, ast.Name):
            if node.id in blocked_names or (node.id.startswith("__") and node.id.endswith("__")):
                if node.id == "open":
                    return None, "ERROR: name 'open' is not allowed (python_calc has no filesystem access; use ctx_grep/ctx_lines for prompt text)"
                return None, f"ERROR: name {node.id!r} is not allowed"
        elif allow_tier1_ro and isinstance(node, ast.Call):
            fn = node.func
            if isinstance(fn, ast.Name) and fn.id == "type":
                if len(node.args) != 1 or node.keywords:
                    return None, "ERROR: only 1-argument type(x) is allowed in read-only sandbox"
            is_open = (isinstance(fn, ast.Name) and fn.id == "open") or (isinstance(fn, ast.Attribute) and fn.attr == "open")
            if is_open:
                mode_node = None
                if len(node.args) >= 2:
                    mode_node = node.args[1]
                for kw in node.keywords:
                    if kw.arg == "mode":
                        mode_node = kw.value
                if mode_node is not None:
                    if not (isinstance(mode_node, ast.Constant) and isinstance(mode_node.value, str)):
                        return None, "ERROR: dynamic open() mode is not allowed in read-only sandbox"
                    mval = mode_node.value.strip()
                    if any(ch in mval for ch in ("w", "a", "x", "+")) or mval not in ("r", "rt", "tr", "rb", "br"):
                        return None, f"ERROR: write mode {mval!r} is not allowed in read-only sandbox"

    # Auto-print final bare expression (REPL ergonomics), unless it's already a print(...) call.
    if tree.body and isinstance(tree.body[-1], ast.Expr):
        last_expr = tree.body[-1].value
        is_print = (
            isinstance(last_expr, ast.Call)
            and isinstance(last_expr.func, ast.Name)
            and last_expr.func.id == "print"
        )
        if not is_print:
            assign = ast.Assign(
                targets=[ast.Name(id="_calc_out", ctx=ast.Store())],
                value=last_expr,
            )
            printer = ast.If(
                test=ast.Compare(
                    left=ast.Name(id="_calc_out", ctx=ast.Load()),
                    ops=[ast.IsNot()],
                    comparators=[ast.Constant(value=None)],
                ),
                body=[
                    ast.Expr(
                        value=ast.Call(
                            func=ast.Name(id="print", ctx=ast.Load()),
                            args=[ast.Name(id="_calc_out", ctx=ast.Load())],
                            keywords=[],
                        )
                    )
                ],
                orelse=[],
            )
            tree.body[-1:] = [assign, printer]
            ast.fix_missing_locations(tree)

    return ast.unparse(tree), None


def _clip_output(out: str) -> str:
    s = (out or "").strip()
    if not s:
        return "(no output)"
    if len(s) > MAX_OUTPUT_CHARS:
        return s[: MAX_OUTPUT_CHARS - 16].rstrip() + "\n... [truncated]"
    return s


class CalcSession:
    """Persistent per-request sandboxed Python REPL.

    Variables, functions, and classes persist across calls within one request (~1-2ms per follow-up call),
    and the isolated subprocess is terminated cleanly when `close()` is called.
    """

    def __init__(
        self,
        *,
        timeout_s: float = DEFAULT_TIMEOUT_S,
        prompt_text: str | None = None,
        worker_socket: str | None = None,
        cwd: str | None = None,
    ):
        self.timeout_s = timeout_s
        self._prompt_text = prompt_text
        self._prompt_sent = False
        self._worker_socket = str(worker_socket) if worker_socket else ""
        self._cwd = str(cwd) if cwd else ""
        self._proc: subprocess.Popen | None = None

    def _ensure_proc(self) -> subprocess.Popen:
        if self._proc is None or self._proc.poll() is not None:
            self._prompt_sent = False
            child_env = {
                "CALC_BASALT_ROOT": _BASALT_ROOT,
                "CALC_SYMPY_SITE": _EXTRA_SYMPY_SITE if os.path.isdir(_EXTRA_SYMPY_SITE) else "",
                "CALC_TIR_WORKER_SOCK": self._worker_socket,
                "CALC_TIR_CWD": self._cwd,
            }
            self._proc = subprocess.Popen(
                [sys.executable, "-I", "-S", "-c", _PERSISTENT_WORKER],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                cwd=tempfile.gettempdir(),
                env=child_env,
                bufsize=1,
            )
        return self._proc

    def run(self, code: str, *, timeout_s: float | None = None) -> tuple[str, float]:
        t0 = time.perf_counter()
        limit = self.timeout_s if timeout_s is None else timeout_s
        prepared, err = _validate_and_prepare(code, allow_tier1_ro=bool(self._worker_socket))
        if err is not None:
            return err, (time.perf_counter() - t0) * 1000.0
        assert prepared is not None

        proc = self._ensure_proc()
        assert proc.stdin is not None and proc.stdout is not None
        try:
            msg: dict = {"code": prepared}
            if self._prompt_text is not None and not self._prompt_sent:
                msg["prompt_text"] = self._prompt_text
                self._prompt_sent = True
            proc.stdin.write(json.dumps(msg) + "\n")
            proc.stdin.flush()
        except Exception as exc:  # noqa: BLE001
            self.close()
            return f"ERROR: sandbox pipe failed: {exc}", (time.perf_counter() - t0) * 1000.0

        ready, _, _ = select.select([proc.stdout], [], [], limit)
        if not ready:
            self.close()
            return f"ERROR: timeout after {limit:.1f}s", (time.perf_counter() - t0) * 1000.0

        try:
            raw = proc.stdout.readline()
        except Exception:
            raw = ""
        if not raw:
            err_text = ""
            try:
                if proc.stderr is not None:
                    err_text = proc.stderr.read().strip()
            except Exception:
                pass
            rc = proc.poll()
            self.close()
            msg = f"ERROR: {err_text}" if err_text else f"ERROR: worker exited (code {rc})"
            return _clip_output(msg), (time.perf_counter() - t0) * 1000.0

        try:
            payload = json.loads(raw)
            out = str(payload.get("out", ""))
        except Exception:
            out = raw
        return _clip_output(out), (time.perf_counter() - t0) * 1000.0

    def close(self) -> None:
        proc = self._proc
        self._proc = None
        if proc is None:
            return
        for pipe in (proc.stdin, proc.stdout, proc.stderr):
            try:
                if pipe:
                    pipe.close()
            except Exception:
                pass
        try:
            proc.kill()
        except Exception:
            pass
        try:
            proc.wait(timeout=1.0)
        except Exception:
            pass


def run_calc(code: str, *, timeout_s: float = DEFAULT_TIMEOUT_S) -> tuple[str, float]:
    """One-shot sandboxed Python execution convenience helper."""
    sess = CalcSession(timeout_s=timeout_s)
    try:
        return sess.run(code, timeout_s=timeout_s)
    finally:
        sess.close()


def format_calc_result(output: str) -> str:
    return f"\n{CALC_RESULT_OPEN}\n{output}\n{CALC_RESULT_CLOSE}\n"


def extract_tool_calc_code(arguments) -> str:
    """Extract Python code or lookup topic string from a tool_call `arguments` dict or JSON string."""
    if isinstance(arguments, dict):
        for key in ("code", "topic", "expression", "expr", "script", "python", "query", "input"):
            val = arguments.get(key)
            if isinstance(val, str) and val.strip():
                return val
        for val in arguments.values():
            if isinstance(val, str) and val.strip():
                return val
        return ""
    raw = str(arguments or "").strip()
    if not raw:
        return ""
    try:
        parsed = json.loads(raw)
        if isinstance(parsed, dict):
            return extract_tool_calc_code(parsed)
        if isinstance(parsed, str):
            return parsed
    except Exception:
        pass
    return raw


def format_inkling2_tool_result(tool_name: str, output: str) -> str:
    """Format a native Inkling-2 `<|message_tool|>` block for seamless KV continuation."""
    return f"<|message_tool|>{tool_name}<|content_text|>{output}<|end_message|>"


def inject_calc_hint(messages: list[dict]) -> list[dict]:
    """Return a copy of `messages` with `CALC_HINT` added to the system prompt (idempotent)."""
    msgs = list(messages)
    for idx, msg in enumerate(msgs):
        if msg.get("role") == "system":
            content = msg.get("content")
            if isinstance(content, str):
                if CALC_HINT in content:
                    return msgs
                m2 = dict(msg)
                m2["content"] = (content.rstrip() + "\n\n" + CALC_HINT) if content.strip() else CALC_HINT
                msgs[idx] = m2
                return msgs
            if isinstance(content, list):
                if any(isinstance(p, dict) and p.get("type") == "text" and CALC_HINT in (p.get("text") or "")
                       for p in content):
                    return msgs
                m2 = copy.deepcopy(msg)
                m2["content"].append({"type": "text", "text": "\n\n" + CALC_HINT})
                msgs[idx] = m2
                return msgs
    return [{"role": "system", "content": CALC_HINT}] + msgs
