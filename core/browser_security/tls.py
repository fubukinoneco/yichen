"""Public HTTPS trust defaults, separate from workspace peer pinning."""

from __future__ import annotations

import os
import ssl

import certifi


def create_public_https_context() -> ssl.SSLContext:
    cafile = os.environ.get("SSL_CERT_FILE")
    capath = os.environ.get("SSL_CERT_DIR")
    if cafile or capath:
        return ssl.create_default_context(cafile=cafile or None, capath=capath or None)
    return ssl.create_default_context(cafile=certifi.where())
