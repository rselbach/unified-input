#!/usr/bin/env python3
"""Verify Unified Input's signed update.json feed before and after Pages deployment."""

from __future__ import annotations

import argparse
import base64
import json
import sys
import tarfile
import time
import urllib.error
import urllib.parse
import urllib.request

FEED_URL = "https://rselbach.github.io/unified-input/update.json"
MAX_FEED_BYTES = 64 * 1024


def extract_update_json(tar_path: str) -> bytes:
    with tarfile.open(tar_path) as archive:
        for member in archive.getmembers():
            name = member.name.removeprefix("./")
            if name == "update.json" and member.isfile():
                extracted = archive.extractfile(member)
                if extracted is not None:
                    data = extracted.read(MAX_FEED_BYTES + 1)
                    if len(data) > MAX_FEED_BYTES:
                        raise SystemExit(f"Candidate feed exceeds {MAX_FEED_BYTES} bytes")
                    return data
    raise SystemExit("The Pages artifact must contain update.json")


def parse_release(feed_bytes: bytes) -> dict:
    try:
        envelope = json.loads(feed_bytes.decode("utf-8"))
        if not isinstance(envelope, dict):
            raise TypeError("envelope must be a JSON object")
        payload_b64 = envelope["payload"]
        if not isinstance(payload_b64, str):
            raise TypeError("payload must be a base64 string")
        payload = base64.b64decode(payload_b64, validate=True)
        release = json.loads(payload.decode("utf-8"))
    except (UnicodeDecodeError, KeyError, TypeError, ValueError, json.JSONDecodeError) as error:
        raise SystemExit(f"Invalid update feed envelope: {error}") from error
    build = release.get("build") if isinstance(release, dict) else None
    if not isinstance(release, dict) or not isinstance(build, int) or isinstance(build, bool) or build <= 0:
        raise SystemExit("Update feed payload does not contain a valid positive integer build")
    return release


def cache_busted_url(feed_url: str) -> str:
    parsed = urllib.parse.urlsplit(feed_url)
    sep = "&" if parsed.query else "?"
    return f"{feed_url}{sep}t={time.time_ns()}"


def fetch_feed(
    feed_url: str,
    max_bytes: int = MAX_FEED_BYTES,
    attempts: int = 3,
    retry_delay: float = 2.0,
) -> bytes | None:
    last_error: Exception | None = None
    for attempt in range(attempts):
        request = urllib.request.Request(
            cache_busted_url(feed_url),
            headers={"Cache-Control": "no-cache"},
        )
        try:
            with urllib.request.urlopen(request, timeout=10) as response:
                data = response.read(max_bytes + 1)
                if len(data) > max_bytes:
                    raise SystemExit(f"Live feed exceeds {max_bytes} bytes")
                return data
        except urllib.error.HTTPError as error:
            code = error.code
            error.close()
            if code == 404:
                return None
            last_error = error
        except (OSError, urllib.error.URLError) as error:
            last_error = error
        if attempt < attempts - 1 and retry_delay > 0:
            time.sleep(retry_delay)
    raise SystemExit(f"Could not fetch live update feed {feed_url}: {last_error}")


def check_advance(
    tar_path: str,
    feed_url: str,
    *,
    allow_same_build: bool = False,
    retry_delay: float = 2.0,
) -> None:
    wanted = extract_update_json(tar_path)
    candidate = parse_release(wanted)
    cand_build = candidate["build"]
    cand_version = candidate.get("version", "unknown")

    live_bytes = fetch_feed(feed_url, retry_delay=retry_delay)
    if live_bytes is None:
        print(
            f"No live feed at {feed_url} (HTTP 404); "
            f"allowing initial publish of {cand_version} build {cand_build}"
        )
        return

    live = parse_release(live_bytes)
    live_build = live["build"]
    live_version = live.get("version", "unknown")
    if cand_build < live_build or (cand_build == live_build and not allow_same_build):
        raise SystemExit(
            f"Refusing to publish {cand_version} build {cand_build}: "
            f"live feed already serves {live_version} build {live_build}"
        )
    if cand_build == live_build:
        print(f"Republishing {cand_version} build {cand_build} (matches live build)")
    else:
        print(
            f"Advancing stable feed from {live_version} build {live_build} "
            f"to {cand_version} build {cand_build}"
        )


def verify_published(
    tar_path: str,
    feed_url: str,
    *,
    attempts: int = 12,
    retry_delay: float = 5.0,
) -> None:
    wanted = extract_update_json(tar_path)
    for attempt in range(attempts):
        request = urllib.request.Request(
            cache_busted_url(feed_url),
            headers={"Cache-Control": "no-cache"},
        )
        try:
            with urllib.request.urlopen(request, timeout=10) as response:
                actual = response.read(len(wanted) + 1)
            if actual == wanted:
                print("Public update.json matches the signed release artifact")
                return
            print(f"Attempt {attempt + 1}: stale update.json", file=sys.stderr)
        except urllib.error.HTTPError as error:
            print(f"Attempt {attempt + 1}: HTTP {error.code}", file=sys.stderr)
            error.close()
        except (OSError, urllib.error.URLError) as error:
            print(f"Attempt {attempt + 1}: {error}", file=sys.stderr)
        if attempt < attempts - 1 and retry_delay > 0:
            time.sleep(retry_delay)

    raise SystemExit("Pages reported success but is not serving the signed update.json")


def _run_self_tests() -> None:
    import http.server
    import io
    import os
    import subprocess
    import tempfile
    import threading
    import unittest

    def make_feed(version: str, build: object) -> bytes:
        payload = json.dumps({"schema": 1, "version": version, "build": build}).encode("utf-8")
        envelope = {
            "payload": base64.b64encode(payload).decode("ascii"),
            "signature": base64.b64encode(b"\x00" * 64).decode("ascii"),
        }
        return json.dumps(envelope).encode("utf-8")

    def make_tar(directory: str, name: str, entries: dict[str, bytes]) -> str:
        path = os.path.join(directory, name)
        with tarfile.open(path, "w") as archive:
            for member_name, data in entries.items():
                info = tarfile.TarInfo(name=member_name)
                info.size = len(data)
                archive.addfile(info, io.BytesIO(data))
        return path

    class FeedServer:
        def __init__(self, responses: list[tuple[int, bytes]]) -> None:
            self.responses = list(responses)
            self.requests: list[str] = []
            server_ref = self

            class Handler(http.server.BaseHTTPRequestHandler):
                def do_GET(self) -> None:
                    server_ref.requests.append(self.path)
                    idx = min(len(server_ref.requests) - 1, len(server_ref.responses) - 1)
                    status, body = server_ref.responses[idx]
                    self.send_response(status)
                    self.send_header("Content-Type", "application/json")
                    self.send_header("Content-Length", str(len(body)))
                    self.end_headers()
                    self.wfile.write(body)

                def log_message(self, format: str, *args: object) -> None:
                    return

            self.httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
            self.thread = threading.Thread(
                target=self.httpd.serve_forever,
                kwargs={"poll_interval": 0.01},
                daemon=True,
            )

        @property
        def url(self) -> str:
            host, port = self.httpd.server_address
            return f"http://{host}:{port}/update.json"

        def __enter__(self) -> FeedServer:
            self.thread.start()
            return self

        def __exit__(self, *args: object) -> None:
            self.httpd.shutdown()
            self.httpd.server_close()
            self.thread.join(timeout=5)

    class VerifyPublishedFeedsTests(unittest.TestCase):
        def setUp(self) -> None:
            self.tmp = tempfile.TemporaryDirectory()
            self.addCleanup(self.tmp.cleanup)

        def test_initial_404_allows_advance(self) -> None:
            tar_path = make_tar(self.tmp.name, "a.tar", {"./update.json": make_feed("0.1.0", 1)})
            with FeedServer([(404, b"not found")]) as srv:
                check_advance(tar_path, srv.url, retry_delay=0)
                self.assertEqual(len(srv.requests), 1)
                self.assertIn("?t=", srv.requests[0])

        def test_advance_higher_build_allowed(self) -> None:
            live = make_feed("0.1.0", 10)
            cand = make_tar(self.tmp.name, "a.tar", {"update.json": make_feed("0.2.0", 11)})
            with FeedServer([(200, live)]) as srv:
                check_advance(cand, srv.url, retry_delay=0)

        def test_equal_and_older_build_rejected(self) -> None:
            live = make_feed("0.2.0", 10)
            same = make_tar(self.tmp.name, "same.tar", {"update.json": make_feed("0.2.0", 10)})
            older = make_tar(self.tmp.name, "older.tar", {"update.json": make_feed("0.1.0", 9)})
            with FeedServer([(200, live)]) as srv:
                with self.assertRaises(SystemExit):
                    check_advance(same, srv.url, retry_delay=0)
                with self.assertRaises(SystemExit):
                    check_advance(older, srv.url, retry_delay=0)

        def test_allow_same_build_for_republish_still_blocks_rollback(self) -> None:
            live = make_feed("0.2.0", 10)
            same = make_tar(self.tmp.name, "same.tar", {"update.json": make_feed("0.2.0", 10)})
            older = make_tar(self.tmp.name, "older.tar", {"update.json": make_feed("0.1.0", 9)})
            with FeedServer([(200, live)]) as srv:
                check_advance(same, srv.url, allow_same_build=True, retry_delay=0)
                with self.assertRaises(SystemExit):
                    check_advance(older, srv.url, allow_same_build=True, retry_delay=0)

        def test_verify_published_matches_after_stale_retry(self) -> None:
            stale = make_feed("0.1.0", 10)
            fresh = make_feed("0.2.0", 11)
            tar_path = make_tar(self.tmp.name, "fresh.tar", {"./update.json": fresh})
            with FeedServer([(200, stale), (200, fresh)]) as srv:
                verify_published(tar_path, srv.url, attempts=3, retry_delay=0)
                self.assertEqual(len(srv.requests), 2)

        def test_verify_published_fails_on_persistent_mismatch(self) -> None:
            stale = make_feed("0.1.0", 10)
            fresh = make_feed("0.2.0", 11)
            tar_path = make_tar(self.tmp.name, "fresh.tar", {"update.json": fresh})
            with FeedServer([(200, stale)]) as srv:
                with self.assertRaises(SystemExit):
                    verify_published(tar_path, srv.url, attempts=3, retry_delay=0)
                self.assertEqual(len(srv.requests), 3)

        def test_invalid_inputs_rejected(self) -> None:
            missing = make_tar(self.tmp.name, "empty.tar", {".nojekyll": b""})
            with self.assertRaises(SystemExit):
                extract_update_json(missing)
            with self.assertRaises(SystemExit):
                parse_release(make_feed("0.1.0", True))
            with self.assertRaises(SystemExit):
                parse_release(make_feed("0.1.0", 0))

        def test_cli_end_to_end(self) -> None:
            feed = make_feed("0.2.0", 20)
            tar_path = make_tar(self.tmp.name, "cli.tar", {"update.json": feed})
            with FeedServer([(404, b"missing"), (200, feed)]) as srv:
                res1 = subprocess.run(
                    [sys.executable, __file__, "--check-advance", "--url", srv.url, tar_path],
                    capture_output=True,
                    text=True,
                )
                self.assertEqual(res1.returncode, 0, res1.stderr)
                res2 = subprocess.run(
                    [sys.executable, __file__, "--url", srv.url, tar_path],
                    capture_output=True,
                    text=True,
                )
                self.assertEqual(res2.returncode, 0, res2.stderr)

    suite = unittest.defaultTestLoader.loadTestsFromTestCase(VerifyPublishedFeedsTests)
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    if not result.wasSuccessful():
        raise SystemExit(1)


def main() -> None:
    parser = argparse.ArgumentParser(
        description="Verify Unified Input's update.json publication on GitHub Pages"
    )
    parser.add_argument(
        "artifact_tar",
        nargs="?",
        help="Path to Pages artifact tarball containing update.json",
    )
    parser.add_argument(
        "--check-advance",
        action="store_true",
        help="Verify the candidate feed advances the currently published build before deploying",
    )
    parser.add_argument(
        "--allow-same-build",
        action="store_true",
        help="With --check-advance, allow republishing the currently live build (still blocks rollbacks)",
    )
    parser.add_argument(
        "--url",
        default=FEED_URL,
        help=f"Override live feed URL (default: {FEED_URL})",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run built-in unit tests against a temporary loopback HTTP server",
    )
    args = parser.parse_args()

    if args.self_test:
        _run_self_tests()
        return

    if args.allow_same_build and not args.check_advance:
        parser.error("--allow-same-build requires --check-advance")
    if not args.artifact_tar:
        parser.error("artifact_tar is required")

    if args.check_advance:
        check_advance(args.artifact_tar, args.url, allow_same_build=args.allow_same_build)
    else:
        verify_published(args.artifact_tar, args.url)


if __name__ == "__main__":
    main()
