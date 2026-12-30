"""Websocket commands for the hostvane Lovelace card.

The card reads one host's whole snapshot from here rather than from its
entities, so it can show readings whose entities are disabled (and the
process lists, which only live in attributes). Like entity states, this is
readable by every logged-in user, so full command lines (the agent's
`names = "full"`), which can carry passwords, are never passed on.
"""

from __future__ import annotations

import time
from typing import Any

import probatio

from homeassistant.components import websocket_api
from homeassistant.config_entries import ConfigEntryState
from homeassistant.core import HomeAssistant, callback
from homeassistant.helpers import device_registry as dr
from homeassistant.helpers import entity_registry as er

from .api import HostvaneError, HostvaneNotSupported
from .const import DOMAIN
from .coordinator import HostvaneCoordinator

MAX_PROCESSES = 50
# What the card shows of a process. An allowlist, so a field a newer agent
# adds isn't handed to every user by default.
PROCESS_FIELDS = (
    "pid",
    "name",
    "user",
    "state",
    "cpu",
    "memory",
    "threads",
    "via",
    "count",
)


@callback
def async_register(hass: HomeAssistant) -> None:
    """Register the card's commands."""
    websocket_api.async_register_command(hass, ws_subscribe)
    websocket_api.async_register_command(hass, ws_realtime)
    websocket_api.async_register_command(hass, ws_processes)


def _coordinator(hass: HomeAssistant, device_id: str) -> HostvaneCoordinator | None:
    device = dr.async_get(hass).async_get(device_id)
    if device is None:
        return None
    # A device has one config entry since HA 2026.12 (config_entry_id); the
    # set it replaces is deprecated there but all 2026.9-2026.11 have.
    if hasattr(device, "config_entry_id"):
        entry_ids = [device.config_entry_id]
    else:
        entry_ids = list(device.config_entries)
    for entry_id in entry_ids:
        entry = hass.config_entries.async_get_entry(entry_id)
        if (
            entry is not None
            and entry.domain == DOMAIN
            and entry.state is ConfigEntryState.LOADED
        ):
            return entry.runtime_data
    return None


def _entities(hass: HomeAssistant, coordinator: HostvaneCoordinator) -> dict[str, str]:
    """Enabled entity ids by key (unique id minus the host prefix)."""
    prefix = f"{coordinator.host_id}_"
    out: dict[str, str] = {}
    for ent in er.async_entries_for_config_entry(
        er.async_get(hass), coordinator.config_entry.entry_id
    ):
        if ent.disabled_by is None and ent.unique_id.startswith(prefix):
            out[ent.unique_id[len(prefix) :]] = ent.entity_id
    return out


def _public(processes: Any) -> list[dict[str, Any]]:
    """Processes with only the fields the card shows."""
    return [
        {k: p[k] for k in PROCESS_FIELDS if k in p}
        for p in processes or []
        if isinstance(p, dict)
    ]


def _metrics(data: dict[str, Any] | None) -> dict[str, Any] | None:
    """The readings, with their process lists cut to the public fields."""
    procs = (data or {}).get("processes")
    if not isinstance(procs, dict):
        return data
    return {
        **data,
        "processes": {
            k: _public(v) if k.startswith("top_") else v for k, v in procs.items()
        },
    }


def _snapshot(hass: HomeAssistant, coordinator: HostvaneCoordinator) -> dict[str, Any]:
    info = coordinator.info
    return {
        "name": coordinator.config_entry.title,
        "state": coordinator.state,
        "since": coordinator.state_since.isoformat(),
        "interval": coordinator.normal_interval,
        "info": {
            k: info.get(k)
            for k in (
                "hostname",
                "kernel",
                "arch",
                "os",
                "hardware",
                "cpus",
                "memory_total",
                "agent_version",
                "pressure_status",
            )
        },
        "metrics": _metrics(coordinator.data),
        "entities": _entities(hass, coordinator),
    }


@websocket_api.websocket_command(
    {
        probatio.Required("type"): "hostvane/subscribe",
        probatio.Required("device_id"): str,
        # Hours of fine-step history to send first; later events carry
        # only the points that are new since the one before.
        probatio.Optional("hours", default=0): probatio.All(
            probatio.Coerce(float), probatio.Range(min=0, max=24)
        ),
    }
)
@websocket_api.async_response
async def ws_subscribe(
    hass: HomeAssistant, connection: websocket_api.ActiveConnection, msg: dict[str, Any]
) -> None:
    """Send the host's snapshot now and after every poll or state change."""
    coordinator = _coordinator(hass, msg["device_id"])
    if coordinator is None:
        connection.send_error(msg["id"], "not_found", "no loaded hostvane host")
        return

    sent = time.time() - msg["hours"] * 3600 if msg["hours"] else None

    @callback
    def forward() -> None:
        nonlocal sent
        snap = _snapshot(hass, coordinator)
        if sent is not None:
            history = coordinator.history.since(sent)
            if history is not None:
                snap["history"] = history
                sent = history["t"][-1]
        connection.send_event(msg["id"], snap)

    connection.subscriptions[msg["id"]] = coordinator.async_add_listener(forward)
    connection.send_result(msg["id"])
    forward()


@websocket_api.websocket_command(
    {
        probatio.Required("type"): "hostvane/realtime",
        probatio.Required("device_id"): str,
    }
)
@callback
def ws_realtime(
    hass: HomeAssistant, connection: websocket_api.ActiveConnection, msg: dict[str, Any]
) -> None:
    """Send the fast readings every second until unsubscribed.

    Only to this connection: entities and the recorder never see them. Any
    user may ask; however many do, the host is polled by one loop.
    """
    coordinator = _coordinator(hass, msg["device_id"])
    if coordinator is None:
        connection.send_error(msg["id"], "not_found", "no loaded hostvane host")
        return

    @callback
    def forward(reading: dict[str, Any] | None) -> None:
        # None: the entry is unloading, and this feed with it.
        connection.send_event(msg["id"], reading or {"ended": True})

    # Confirmed first: the feed starts at once, and may have a reading already.
    connection.send_result(msg["id"])
    connection.subscriptions[msg["id"]] = coordinator.realtime.async_subscribe(forward)


@websocket_api.websocket_command(
    {
        probatio.Required("type"): "hostvane/processes",
        probatio.Required("device_id"): str,
        probatio.Optional("sort", default="cpu"): probatio.In(["cpu", "memory"]),
        probatio.Optional("limit", default=10): probatio.All(
            int, probatio.Range(min=1, max=MAX_PROCESSES)
        ),
    }
)
@websocket_api.async_response
async def ws_processes(
    hass: HomeAssistant, connection: websocket_api.ActiveConnection, msg: dict[str, Any]
) -> None:
    """The host's top processes, straight from the agent's last scan."""
    coordinator = _coordinator(hass, msg["device_id"])
    if coordinator is None:
        connection.send_error(msg["id"], "not_found", "no loaded hostvane host")
        return
    try:
        result = await coordinator.client.processes(msg["sort"], msg["limit"])
    except HostvaneNotSupported:
        connection.send_error(msg["id"], "not_supported", "process collection is off")
        return
    except HostvaneError as err:
        connection.send_error(msg["id"], "unavailable", str(err))
        return
    connection.send_result(
        msg["id"],
        {
            "age": result.get("age"),
            "processes": _public(result.get("processes")),
        },
    )
