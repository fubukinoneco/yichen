from __future__ import annotations

import threading
import time


def blocked_worker(ready: threading.Event, release: threading.Event) -> None:
    ready.set()
    release.wait(timeout=300)


def main() -> None:
    ready = threading.Event()
    release = threading.Event()
    worker = threading.Thread(
        target=blocked_worker,
        args=(ready, release),
        name="observer-fixture-worker",
        daemon=True,
    )
    worker.start()
    ready.wait(timeout=5)
    while True:
        time.sleep(1)


if __name__ == "__main__":
    main()
