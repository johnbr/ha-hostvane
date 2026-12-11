"""Constants for the hostvane integration."""

from __future__ import annotations

from typing import Final

DOMAIN: Final = "hostvane"

CONF_TOKEN: Final = "token"
CONF_FINGERPRINT: Final = "fingerprint"
CONF_SCAN_INTERVAL: Final = "scan_interval"
CONF_HOLD_ASLEEP: Final = "hold_while_asleep"

DEFAULT_PORT: Final = 9640
DEFAULT_SCAN_INTERVAL: Final = 60
MIN_SCAN_INTERVAL: Final = 10
MAX_SCAN_INTERVAL: Final = 600
REQUEST_TIMEOUT: Final = 10
DEFAULT_HOLD_ASLEEP: Final = True

# Host states, as `sensor.<host>_status` reports them.
STATE_ONLINE: Final = "online"
STATE_ASLEEP: Final = "asleep"
STATE_REBOOTING: Final = "rebooting"
STATE_STOPPED: Final = "stopped"
STATE_OFFLINE: Final = "offline"
STATES: Final = [
    STATE_ONLINE,
    STATE_ASLEEP,
    STATE_REBOOTING,
    STATE_STOPPED,
    STATE_OFFLINE,
]

# Poll this rarely while a host sleeps; the event stream says when it wakes.
ASLEEP_INTERVAL: Final = 300
# A host announced as rebooting that is still silent after this is offline.
REBOOT_GRACE: Final = 900
# Seconds the agent holds an event request open.
EVENT_WAIT: Final = 55

# The agent API this integration speaks. A newer agent keeps serving v1.
API_VERSION: Final = 1
