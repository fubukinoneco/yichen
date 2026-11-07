from __future__ import annotations

import argparse
import contextlib
import hashlib
import http.client
import os
import re
import time
from collections.abc import Iterator
from pathlib import Path
from urllib.error import HTTPError, URLError
from urllib.parse import urlparse
from urllib.request import HTTPRedirectHandler, Request, build_opener

if os.name == "nt":
    import msvcrt
else:
    import fcntl


CHUNK_SIZE = 1024 * 1024
PROGRESS_STEP = 16 * 1024 * 1024
MINIMUM_RATE = 1024
RATE_WINDOW_SECONDS = 30
CONTENT_RANGE_PATTERN = re.compile(r"^bytes (\d+)-(\d+)/(\d+)$")


class DownloadIntegrityError(RuntimeError):
    pass


class HttpsOnlyRedirectHandler(HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        if urlparse(newurl).scheme.casefold() != "https":
            raise HTTPError(newurl, code, "download redirect left HTTPS", headers, fp)
        return super().redirect_request(req, fp, code, msg, headers, newurl)


HTTPS_OPENER = build_opener(HttpsOnlyRedirectHandler())


def file_sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(CHUNK_SIZE), b""):
            digest.update(chunk)
    return digest.hexdigest()


def verify_file(path: Path, expected_size: int, expected_sha256: str) -> bool:
    return (
        path.is_file()
        and path.stat().st_size == expected_size
        and file_sha256(path) == expected_sha256
    )


def verify_completed_download(
    partial: Path,
    target: Path,
    expected_size: int,
    expected_sha256: str,
) -> bool:
    if not partial.is_file() or partial.stat().st_size != expected_size:
        return False
    if file_sha256(partial) != expected_sha256:
        raise DownloadIntegrityError(
            "downloaded file SHA-256 does not match its manifest"
        )
    os.replace(partial, target)
    print(f"locked file downloaded and verified: {target}", flush=True)
    return True


@contextlib.contextmanager
def target_lock(target: Path) -> Iterator[None]:
    lock_path = Path(f"{target}.lock")
    lock_path.parent.mkdir(parents=True, exist_ok=True)
    lock_file = lock_path.open("a+b")
    if lock_file.seek(0, os.SEEK_END) == 0:
        lock_file.write(b"\0")
        lock_file.flush()

    try:
        lock_file.seek(0)
        if os.name == "nt":
            msvcrt.locking(lock_file.fileno(), msvcrt.LK_NBLCK, 1)
        else:
            fcntl.flock(lock_file.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError as error:
        lock_file.close()
        raise RuntimeError(f"another download is active for {target}") from error

    try:
        yield
    finally:
        try:
            lock_file.seek(0)
            if os.name == "nt":
                msvcrt.locking(lock_file.fileno(), msvcrt.LK_UNLCK, 1)
            else:
                fcntl.flock(lock_file.fileno(), fcntl.LOCK_UN)
        finally:
            lock_file.close()


def open_download(url: str, offset: int, expected_size: int, timeout: float):
    headers = {
        "Accept-Encoding": "identity",
        "User-Agent": "YiChen locked runtime downloader",
    }
    if offset:
        headers["Range"] = f"bytes={offset}-"
    response = HTTPS_OPENER.open(Request(url, headers=headers), timeout=timeout)
    if urlparse(response.geturl()).scheme != "https":
        response.close()
        raise RuntimeError("download redirect left HTTPS")
    if offset:
        content_range = response.headers.get("Content-Range", "")
        range_match = CONTENT_RANGE_PATTERN.fullmatch(content_range)
        valid_range = bool(
            range_match
            and int(range_match.group(1)) == offset
            and int(range_match.group(2)) >= offset
            and int(range_match.group(2)) < expected_size
            and int(range_match.group(3)) == expected_size
        )
        if response.status != 206 or not valid_range:
            response.close()
            response = HTTPS_OPENER.open(
                Request(
                    url,
                    headers={
                        key: value for key, value in headers.items() if key != "Range"
                    },
                ),
                timeout=timeout,
            )
            if urlparse(response.geturl()).scheme != "https":
                response.close()
                raise RuntimeError("download redirect left HTTPS")
            if response.status != 200:
                response.close()
                raise RuntimeError("server returned an invalid full-download response")
            offset = 0
    elif response.status != 200:
        response.close()
        raise RuntimeError("server returned an invalid full-download response")
    return response, offset


def download(
    url: str,
    target: Path,
    expected_size: int,
    expected_sha256: str,
    retries: int,
    timeout: float,
    attempt_timeout: float = 900,
) -> None:
    if urlparse(url).scheme != "https":
        raise ValueError("download URL must use HTTPS")
    if expected_size < 1:
        raise ValueError("expected size must be positive")
    if timeout <= 0 or attempt_timeout <= 0:
        raise ValueError("download timeouts must be positive")
    expected_sha256 = expected_sha256.casefold()
    if len(expected_sha256) != 64 or any(
        char not in "0123456789abcdef" for char in expected_sha256
    ):
        raise ValueError("expected SHA-256 must be 64 hexadecimal characters")

    target.parent.mkdir(parents=True, exist_ok=True)
    with target_lock(target):
        download_with_lock(
            url,
            target,
            expected_size,
            expected_sha256,
            retries,
            timeout,
            attempt_timeout,
        )


def download_with_lock(
    url: str,
    target: Path,
    expected_size: int,
    expected_sha256: str,
    retries: int,
    timeout: float,
    attempt_timeout: float,
) -> None:
    partial = Path(f"{target}.partial")
    if target.exists():
        if verify_file(target, expected_size, expected_sha256):
            print(f"locked file already verified: {target}", flush=True)
            return
        raise RuntimeError("existing locked file does not match its manifest")
    if partial.exists() and partial.stat().st_size > expected_size:
        raise RuntimeError("partial file exceeds the locked size")

    attempts_remaining = max(retries, 0) + 1
    attempt_limit = attempts_remaining
    attempt = 0
    integrity_retry_used = False
    while attempts_remaining > 0:
        attempt += 1
        attempts_remaining -= 1
        offset = partial.stat().st_size if partial.exists() else 0
        print(
            f"download attempt {attempt}/{attempt_limit}, starting at byte {offset}",
            flush=True,
        )
        try:
            if verify_completed_download(
                partial,
                target,
                expected_size,
                expected_sha256,
            ):
                return

            attempt_started = time.monotonic()
            response, write_offset = open_download(
                url,
                offset,
                expected_size,
                timeout,
            )
            if offset and not write_offset:
                print("server rejected resume; restarting at byte 0", flush=True)
            mode = "ab" if write_offset else "wb"
            downloaded = write_offset
            next_progress = downloaded + PROGRESS_STEP
            rate_window_started = time.monotonic()
            rate_window_bytes = downloaded
            with response, partial.open(mode) as output:
                read_chunk = getattr(response, "read1", response.read)
                while chunk := read_chunk(CHUNK_SIZE):
                    if downloaded + len(chunk) > expected_size:
                        raise RuntimeError("download exceeded the locked size")
                    output.write(chunk)
                    downloaded += len(chunk)
                    now = time.monotonic()
                    if now - attempt_started > attempt_timeout:
                        raise TimeoutError("download attempt exceeded its time limit")
                    if now - rate_window_started >= RATE_WINDOW_SECONDS:
                        rate = (downloaded - rate_window_bytes) / (
                            now - rate_window_started
                        )
                        if rate < MINIMUM_RATE:
                            raise TimeoutError("download transfer rate remained too low")
                        rate_window_started = now
                        rate_window_bytes = downloaded
                    if downloaded >= next_progress:
                        percent = downloaded * 100 / expected_size
                        print(
                            f"downloaded {downloaded}/{expected_size} bytes ({percent:.1f}%)",
                            flush=True,
                        )
                        next_progress = downloaded + PROGRESS_STEP
            if downloaded < expected_size:
                raise RuntimeError("download ended before the locked size")
            if verify_completed_download(
                partial,
                target,
                expected_size,
                expected_sha256,
            ):
                return
        except DownloadIntegrityError as error:
            if integrity_retry_used:
                raise
            integrity_retry_used = True
            partial.unlink(missing_ok=True)
            attempts_remaining += 1
            attempt_limit += 1
            print(
                f"download integrity check failed: {error}; retrying from byte 0",
                flush=True,
            )
        except (
            HTTPError,
            URLError,
            http.client.HTTPException,
            OSError,
            TimeoutError,
            RuntimeError,
        ) as error:
            if attempts_remaining <= 0:
                raise
            delay = min(2 ** (attempt - 1), 16)
            print(
                f"download attempt {attempt} failed: {error}; retrying in {delay}s",
                flush=True,
            )
            time.sleep(delay)

    raise RuntimeError("locked file download exhausted retries")


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--url", required=True)
    parser.add_argument("--target", type=Path, required=True)
    parser.add_argument("--expected-size", type=int, required=True)
    parser.add_argument("--expected-sha256", required=True)
    parser.add_argument("--retries", type=int, default=5)
    parser.add_argument("--timeout", type=float, default=30)
    parser.add_argument("--attempt-timeout", type=float, default=900)
    args = parser.parse_args()
    download(
        args.url,
        args.target,
        args.expected_size,
        args.expected_sha256,
        args.retries,
        args.timeout,
        args.attempt_timeout,
    )


if __name__ == "__main__":
    main()
