"""The pairing-string parser."""

import pytest

from custom_components.hostvane.pairing import PairingError, parse

from .conftest import FP, TOKEN


def test_parse_tls() -> None:
    p = parse(f"  hostvane://norm.lan:9640?token={TOKEN}&fp=sha256:{FP}\n")
    assert (p.host, p.port, p.token, p.fingerprint) == ("norm.lan", 9640, TOKEN, FP)


def test_parse_ipv6_and_colon_fingerprint() -> None:
    colons = ":".join(FP[i : i + 2] for i in range(0, 64, 2)).upper()
    p = parse(f"hostvane://[fd00::3]:9640?token={TOKEN}&fp=SHA256:{colons}")
    assert p.host == "fd00::3"
    assert p.fingerprint == FP


def test_parse_plain_loopback() -> None:
    p = parse(f"hostvane://127.0.0.1:9640?token={TOKEN}&tls=0")
    assert p.fingerprint is None


@pytest.mark.parametrize(
    ("text", "reason"),
    [
        ("http://norm:9640", "not_pairing_string"),
        ("hostvane://norm?token=" + TOKEN, "not_pairing_string"),
        ("hostvane://norm:99999?token=" + TOKEN, "not_pairing_string"),
        (f"hostvane://norm:9640?token=xyz&fp=sha256:{FP}", "bad_token"),
        (f"hostvane://norm:9640?fp=sha256:{FP}", "bad_token"),
        (f"hostvane://norm:9640?token={TOKEN}", "bad_fingerprint"),
        # Plain HTTP is for loopback only.
        (f"hostvane://192.168.1.20:9640?token={TOKEN}&tls=0", "bad_fingerprint"),
        (f"hostvane://norm:9640?token={TOKEN}&tls=0", "bad_fingerprint"),
        (f"hostvane://norm:9640?token={TOKEN}&fp=sha256:abcd", "bad_fingerprint"),
    ],
)
def test_parse_rejects(text: str, reason: str) -> None:
    with pytest.raises(PairingError) as err:
        parse(text)
    assert str(err.value) == reason
