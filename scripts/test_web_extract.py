#!/usr/bin/env python3
"""Unit tests for scripts/web_extract.py (HTML readability, PDF extraction, plain text, CLI)."""
from __future__ import annotations

import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPTS_DIR = Path(__file__).resolve().parent
if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

import pymupdf  # type: ignore
import web_extract


NOISY_HTML = """<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <title>Modesty Systems Guide</title>
  <style>.cookie-banner { display: block; }</style>
  <script>window.__tracking = "SECRET_TRACKER_TOKEN";</script>
</head>
<body class="has-sidebar">
  <header role="banner">
    <nav role="navigation">
      <a href="/home">Home</a>
      <a href="/pricing">Pricing</a>
      <a href="/login">Sign In</a>
    </nav>
  </header>

  <div id="cookie-consent-modal" class="cookie-banner">
    We use cookies! Accept all cookies now.
  </div>

  <aside class="sidebar">
    <h3>Sponsored Ad</h3>
    <div class="advert-box">Buy Widgets Now 99% Off</div>
  </aside>

  <main role="main">
    <article>
      <h1>Deterministic Verification in Sovereign Stacks</h1>
      <p>
        Sovereign inference stacks combine local retrieval with strict sandboxed execution.
        Read the <a href="/docs/architecture">architecture specification</a> for details.
      </p>
      <h2>Core Invariants</h2>
      <ul>
        <li>Zero PII contamination across accounting scopes.</li>
        <li>Zero silent disk mutation without explicit user approval.</li>
      </ul>
      <pre><code>fn verify(seed: u64) -&gt; bool {
    seed % 2 == 0
}</code></pre>
      <table>
        <thead>
          <tr><th>Component</th><th>Port</th></tr>
        </thead>
        <tbody>
          <tr><td>Basalt TIR</td><td>8010</td></tr>
          <tr><td>SearXNG</td><td>8888</td></tr>
        </tbody>
      </table>
    </article>
  </main>

  <footer role="contentinfo" class="site-footer">
    Copyright 2026 Example Corp. All rights reserved.
  </footer>
  <noscript>Enable JavaScript to see ads.</noscript>
  <svg><text>SVG_NOISE_LABEL</text></svg>
</body>
</html>
"""


def _make_synthetic_pdf_bytes() -> bytes:
    doc = pymupdf.open()
    doc.set_metadata({"title": "Synthetic Technical Report"})
    p1 = doc.new_page()
    p1.insert_text((72, 72), "Page One: Sovereign Intelligence Architecture Overview.")
    p1.insert_text((72, 100), "Key finding: local SearXNG avoids commercial API lock-in.")
    p2 = doc.new_page()
    p2.insert_text((72, 72), "Page Two: Verification Benchmark Results.")
    p2.insert_text((72, 100), "All 42 deterministic checks passed with zero regressions.")
    data = doc.tobytes()
    doc.close()
    return data


class WebExtractTests(unittest.TestCase):
    def test_noisy_html_strips_boilerplate_and_preserves_markdown(self) -> None:
        out = web_extract.extract_bytes(
            NOISY_HTML.encode("utf-8"),
            content_type="text/html; charset=utf-8",
            url="https://example.org/blog/sovereign",
            max_chars=16000,
        )
        self.assertEqual(out["extractor"], "bs4+html2text")
        self.assertEqual(out["title"], "Modesty Systems Guide")
        self.assertFalse(out["truncated"])
        md = out["content_markdown"]
        self.assertEqual(out["char_count"], len(md))

        # Core article content preserved
        self.assertIn("Deterministic Verification in Sovereign Stacks", md)
        self.assertIn("Core Invariants", md)
        self.assertIn("Zero PII contamination across accounting scopes.", md)
        self.assertIn("https://example.org/docs/architecture", md)
        self.assertIn("fn verify(seed: u64) -> bool", md)
        self.assertIn("Basalt TIR", md)
        self.assertIn("8010", md)

        # Boilerplate stripped
        for forbidden in (
            "SECRET_TRACKER_TOKEN",
            "Accept all cookies",
            "Buy Widgets Now",
            "Copyright 2026 Example Corp",
            "Enable JavaScript to see ads",
            "SVG_NOISE_LABEL",
            "Sign In",
        ):
            self.assertNotIn(forbidden, md, f"Boilerplate leaked into markdown: {forbidden}")

    def test_html_paragraph_density_fallback_without_article_tag(self) -> None:
        html = """<!doctype html>
        <html><head><title>Density Page</title></head><body>
          <div class="navbar"><a href="/a">A</a> <a href="/b">B</a> <a href="/c">C</a></div>
          <div id="content-wrapper">
            <p>First long technical paragraph explaining how bubblewrap isolates build artifacts and verification steps cleanly.</p>
            <p>Second paragraph describing reproducible tool execution, deterministic exit codes, and structured JSON diagnostics.</p>
          </div>
          <div class="footer-links"><a href="/tos">TOS</a> <a href="/privacy">Privacy</a></div>
        </body></html>
        """
        out = web_extract.extract_bytes(html.encode("utf-8"), content_type="text/html")
        self.assertEqual(out["extractor"], "bs4+html2text")
        self.assertIn("bubblewrap isolates build artifacts", out["content_markdown"])
        self.assertIn("structured JSON diagnostics", out["content_markdown"])
        self.assertNotIn("/tos", out["content_markdown"])

    def test_synthetic_pdf_extraction_by_magic_and_content_type(self) -> None:
        pdf_bytes = _make_synthetic_pdf_bytes()
        # Magic-byte detection even without Content-Type header
        out = web_extract.extract_bytes(
            pdf_bytes,
            content_type="",
            url="https://example.org/files/report.pdf",
            max_chars=16000,
        )
        self.assertEqual(out["extractor"], "pymupdf")
        self.assertEqual(out["title"], "Synthetic Technical Report")
        self.assertFalse(out["truncated"])
        md = out["content_markdown"]
        self.assertEqual(out["char_count"], len(md))
        self.assertIn("## Page 1", md)
        self.assertIn("Sovereign Intelligence Architecture Overview", md)
        self.assertIn("## Page 2", md)
        self.assertIn("All 42 deterministic checks passed", md)

    def test_plain_text_and_truncation(self) -> None:
        text = ("Line of deterministic log output.\n" * 40).encode("utf-8")
        out = web_extract.extract_bytes(
            text,
            content_type="text/plain; charset=utf-8",
            url="https://example.org/logs/build.txt",
            max_chars=120,
        )
        self.assertEqual(out["extractor"], "plain")
        self.assertEqual(out["title"], "build.txt")
        self.assertTrue(out["truncated"])
        self.assertLessEqual(out["char_count"], 120)
        self.assertEqual(out["char_count"], len(out["content_markdown"]))

    def test_cli_stdin_and_file_modes(self) -> None:
        script = str(SCRIPTS_DIR / "web_extract.py")
        proc = subprocess.run(
            [
                sys.executable,
                script,
                "--content-type",
                "text/html",
                "--url",
                "https://example.org/guide",
                "--max-chars",
                "4000",
            ],
            input=NOISY_HTML.encode("utf-8"),
            capture_output=True,
            check=True,
        )
        data = json.loads(proc.stdout.decode("utf-8"))
        self.assertEqual(data["extractor"], "bs4+html2text")
        self.assertIn("Deterministic Verification", data["content_markdown"])

        pdf_bytes = _make_synthetic_pdf_bytes()
        with tempfile.NamedTemporaryFile(suffix=".pdf", delete=False) as tf:
            tf.write(pdf_bytes)
            tf_path = Path(tf.name)
        try:
            proc2 = subprocess.run(
                [sys.executable, script, "--file", str(tf_path), "--content-type", "application/pdf"],
                capture_output=True,
                check=True,
            )
            data2 = json.loads(proc2.stdout.decode("utf-8"))
            self.assertEqual(data2["extractor"], "pymupdf")
            self.assertIn("## Page 2", data2["content_markdown"])
        finally:
            tf_path.unlink(missing_ok=True)


if __name__ == "__main__":
    unittest.main()
