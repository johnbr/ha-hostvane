"""Diagnostics: the agent's info and latest metrics, token redacted."""

from __future__ import annotations

from typing import Any

from homeassistant.components.diagnostics import async_redact_data
from homeassistant.core import HomeAssistant

from .const import CONF_TOKEN
from .coordinator import HostvaneConfigEntry

TO_REDACT = {CONF_TOKEN}
# Full command lines (only with the agent's `names = "full"`) can carry
# passwords; diagnostics get attached to public issues.
METRICS_REDACT = {"command"}


async def async_get_config_entry_diagnostics(
    hass: HomeAssistant, entry: HostvaneConfigEntry
) -> dict[str, Any]:
    """Return what the integration knows about this host."""
    coordinator = entry.runtime_data
    return {
        "entry": async_redact_data(dict(entry.data), TO_REDACT),
        "options": dict(entry.options),
        "state": coordinator.state,
        "state_since": coordinator.state_since.isoformat(),
        "info": coordinator.info,
        "metrics": async_redact_data(coordinator.data or {}, METRICS_REDACT),
    }
