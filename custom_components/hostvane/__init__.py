"""The hostvane integration: Linux host metrics from the hostvane agent."""

from __future__ import annotations

from collections.abc import Mapping
from pathlib import Path
from typing import Any

from homeassistant.const import CONF_HOST, CONF_PORT, Platform
from homeassistant.core import HomeAssistant
from homeassistant.exceptions import ConfigEntryAuthFailed, ConfigEntryNotReady
from homeassistant.helpers import config_validation as cv
from homeassistant.helpers import issue_registry as ir
from homeassistant.helpers.aiohttp_client import async_get_clientsession
from homeassistant.helpers.typing import ConfigType
from homeassistant.loader import async_get_integration

from .api import HostvaneAuthError, HostvaneClient, HostvaneError
from .const import (
    CONF_FINGERPRINT,
    CONF_HOLD_ASLEEP,
    CONF_SCAN_INTERVAL,
    CONF_TOKEN,
    DEFAULT_HOLD_ASLEEP,
    DEFAULT_SCAN_INTERVAL,
    DOMAIN,
    STATE_ASLEEP,
)
from .coordinator import HostvaneConfigEntry, HostvaneCoordinator, host_store
from .websocket import async_register as async_register_websocket

PLATFORMS: list[Platform] = [Platform.BINARY_SENSOR, Platform.SENSOR]
CONFIG_SCHEMA = cv.config_entry_only_config_schema(DOMAIN)
CARD_URL = "/hostvane/hostvane-card.js"


async def async_setup(hass: HomeAssistant, config: ConfigType) -> bool:
    """Serve the Lovelace card and register its websocket commands."""
    async_register_websocket(hass)
    # Both are always loaded in a real install; tests run without them.
    if "frontend" in hass.config.components and hass.http is not None:
        from homeassistant.components.frontend import add_extra_js_url
        from homeassistant.components.http import StaticPathConfig

        version = (await async_get_integration(hass, DOMAIN)).version
        path = Path(__file__).parent / "frontend" / "hostvane-card.js"
        await hass.http.async_register_static_paths(
            [StaticPathConfig(CARD_URL, str(path), False)]
        )
        add_extra_js_url(hass, f"{CARD_URL}?v={version}")
    return True


def client_for(hass: HomeAssistant, data: dict) -> HostvaneClient:
    """Build a client from config entry data."""
    return HostvaneClient(
        async_get_clientsession(hass),
        data[CONF_HOST],
        data[CONF_PORT],
        data[CONF_TOKEN],
        data.get(CONF_FINGERPRINT),
    )


def _options(entry: HostvaneConfigEntry) -> tuple[int, bool]:
    return (
        int(entry.options.get(CONF_SCAN_INTERVAL, DEFAULT_SCAN_INTERVAL)),
        bool(entry.options.get(CONF_HOLD_ASLEEP, DEFAULT_HOLD_ASLEEP)),
    )


async def async_setup_entry(hass: HomeAssistant, entry: HostvaneConfigEntry) -> bool:
    """Connect to the agent and set up its entities."""
    client = client_for(hass, dict(entry.data))
    store = host_store(hass, entry.entry_id)
    interval, hold_asleep = _options(entry)
    cached = await store.async_load() or {}
    restore = False
    try:
        info = await client.info()
    except HostvaneAuthError as err:
        raise ConfigEntryAuthFailed(str(err)) from err
    except HostvaneError as err:
        # A host that went to sleep before HA restarted can't answer; show
        # it as asleep with its last readings instead of failing setup.
        restore = (
            hold_asleep
            and cached.get("state") == STATE_ASLEEP
            and bool(cached.get("info"))
            and bool(cached.get("metrics"))
        )
        if not restore:
            raise ConfigEntryNotReady(str(err)) from err
        info = cached["info"]

    coordinator = HostvaneCoordinator(
        hass, entry, client, info, interval, hold_asleep, store
    )
    if restore:
        coordinator.restore_asleep(cached)
    await coordinator.async_config_entry_first_refresh()
    coordinator.update_issues()
    coordinator.connection = _connection(entry.data)
    entry.runtime_data = coordinator
    entry.async_on_unload(entry.add_update_listener(_entry_updated))
    entry.async_on_unload(coordinator.realtime.async_stop)
    await hass.config_entries.async_forward_entry_setups(entry, PLATFORMS)
    if coordinator.supports_events:
        entry.async_create_background_task(
            hass, coordinator.async_listen_events(), f"{coordinator.name} events"
        )
    return True


async def _entry_updated(hass: HomeAssistant, entry: HostvaneConfigEntry) -> None:
    """Apply an entry change: a reload for new connection details (re-paired,
    or the host moved), new options in place."""
    coordinator = entry.runtime_data
    if _connection(entry.data) != coordinator.connection:
        hass.config_entries.async_schedule_reload(entry.entry_id)
        return
    coordinator.set_options(*_options(entry))
    await coordinator.async_request_refresh()


def _connection(data: Mapping[str, Any]) -> tuple[Any, ...]:
    """What the client was built from: a change needs a new client."""
    return (
        data.get(CONF_HOST),
        data.get(CONF_PORT),
        data.get(CONF_TOKEN),
        data.get(CONF_FINGERPRINT),
    )


async def async_unload_entry(hass: HomeAssistant, entry: HostvaneConfigEntry) -> bool:
    """Unload a config entry."""
    return await hass.config_entries.async_unload_platforms(entry, PLATFORMS)


async def async_remove_entry(hass: HomeAssistant, entry: HostvaneConfigEntry) -> None:
    """Forget the cached state and repairs of a removed host."""
    await host_store(hass, entry.entry_id).async_remove()
    ir.async_delete_issue(hass, DOMAIN, f"psi_unavailable_{entry.entry_id}")
