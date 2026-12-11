"""Constants for the hostvane integration."""

from __future__ import annotations

from typing import Final

DOMAIN: Final = "hostvane"

CONF_TOKEN: Final = "token"
CONF_FINGERPRINT: Final = "fingerprint"
CONF_SCAN_INTERVAL: Final = "scan_interval"

DEFAULT_PORT: Final = 9640
DEFAULT_SCAN_INTERVAL: Final = 30
MIN_SCAN_INTERVAL: Final = 10
MAX_SCAN_INTERVAL: Final = 600
REQUEST_TIMEOUT: Final = 10

# The agent API this integration speaks. A newer agent keeps serving v1.
API_VERSION: Final = 1
