"""Websocket commands for the hostvane Lovelace card.

The card reads one host's whole snapshot from here rather than from its
entities, so it can show readings whose entities are disabled (and the
process lists, which only live in attributes). Nothing is served that an
authenticated user could not already read from the host's entities.
"""

from __future__ import annotations

import time
from typing import Any

import voluptuous as vol

from homeassistant.components import websocket_api
from homeassistant.config_entries import ConfigEntryState
from homeassistant.core import HomeAssistant, callback
from homeassistant.helpers import device_registry as dr
from homeassistant.helpers import entity_registry as er

from .api import HostvaneError, HostvaneNotSupported
from .const import DOMAIN
from .coordinator import HostvaneCoordinator

MAX_PROCESSES = 50


@callback
def async_register(hass: HomeAssistant) -> None:
    """Register the card's commands."""
    websocket_api.async_register_command(hass, ws_subscribe)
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
        "metrics": coordinator.data,
        "entities": _entities(hass, coordinator),
    }


@websocket_api.websocket_command(
    {
        vol.Required("type"): "hostvane/subscribe",
        vol.Required("device_id"): str,
        # Hours of fine-step history to send first; later events carry
        # only the points that are new since the one before.
        vol.Optional("hours", default=0): vol.All(
            vol.Coerce(float), vol.Range(min=0, max=24)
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
        vol.Required("type"): "hostvane/processes",
        vol.Required("device_id"): str,
        vol.Optional("sort", default="cpu"): vol.In(["cpu", "memory"]),
        vol.Optional("limit", default=10): vol.All(
            int, vol.Range(min=1, max=MAX_PROCESSES)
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
            "processes": result.get("processes") or [],
        },
    )
