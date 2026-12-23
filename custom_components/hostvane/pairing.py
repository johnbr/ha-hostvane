"""Parse the pairing string `hostvane pair` prints.

    hostvane://<host>:<port>?token=<hex>&fp=sha256:<hex>
    hostvane://127.0.0.1:<port>?token=<hex>&tls=0      (loopback, plain HTTP)

Kept free of Home Assistant imports so it can be tested on its own.
"""

from __future__ import annotations

import re
from dataclasses import dataclass
from ipaddress import ip_address
from urllib.parse import parse_qs, urlsplit

_HEX = re.compile(r"^[0-9a-f]+$")


class PairingError(ValueError):
    """The pairing string is malformed."""


@dataclass(frozen=True)
class Pairing:
    """Everything needed to reach one agent."""

    host: str
    port: int
    token: str
    # Hex SHA-256 of the agent's certificate, or None for plain HTTP.
    fingerprint: str | None


def is_loopback(host: str) -> bool:
    """Whether a host name or address stays on this machine."""
    if host == "localhost":
        return True
    try:
        return ip_address(host.strip("[]")).is_loopback
    except ValueError:
        return False


def parse(text: str) -> Pairing:
    """Parse a pairing string, raising PairingError with a short reason."""
    text = text.strip()
    if not text.startswith("hostvane://"):
        raise PairingError("not_pairing_string")
    try:
        parts = urlsplit(text)
        host = parts.hostname
        port = parts.port
    except ValueError as err:
        raise PairingError("not_pairing_string") from err
    if not host or port is None or not 0 < port < 65536:
        raise PairingError("not_pairing_string")
    query = parse_qs(parts.query)
    token = (query.get("token") or [""])[0].strip().lower()
    if len(token) < 32 or len(token) > 256 or not _HEX.match(token):
        raise PairingError("bad_token")
    fp_raw = (query.get("fp") or [""])[0].strip().lower()
    plain = (query.get("tls") or [""])[0] == "0"
    if fp_raw:
        fp = fp_raw.removeprefix("sha256:").replace(":", "")
        if len(fp) != 64 or not _HEX.match(fp):
            raise PairingError("bad_fingerprint")
        return Pairing(host, port, token, fp)
    # Without a certificate the token would cross the network in the clear.
    # The agent only offers that on loopback, so accept it nowhere else.
    if not plain or not is_loopback(host):
        raise PairingError("bad_fingerprint")
    return Pairing(host, port, token, None)
