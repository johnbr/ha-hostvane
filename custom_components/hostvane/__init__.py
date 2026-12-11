"""The hostvane integration: Linux host metrics from the hostvane agent."""

from __future__ import annotations

from datetime import timedelta

from homeassistant.const import CONF_HOST, CONF_PORT, Platform
from homeassistant.core import HomeAssistant
from homeassistant.exceptions import ConfigEntryAuthFailed, ConfigEntryNotReady
from homeassistant.helpers.aiohttp_client import async_get_clientsession

from .api import HostvaneAuthError, HostvaneClient, HostvaneError
from .const import (
    CONF_FINGERPRINT,
    CONF_SCAN_INTERVAL,
    CONF_TOKEN,
    DEFAULT_SCAN_INTERVAL,
)
from .coordinator import HostvaneConfigEntry, HostvaneCoordinator

PLATFORMS: list[Platform] = [Platform.SENSOR]


def client_for(hass: HomeAssistant, data: dict) -> HostvaneClient:
    """Build a client from config entry data."""
    return HostvaneClient(
        async_get_clientsession(hass),
        data[CONF_HOST],
        data[CONF_PORT],
        data[CONF_TOKEN],
        data.get(CONF_FINGERPRINT),
    )


async def async_setup_entry(hass: HomeAssistant, entry: HostvaneConfigEntry) -> bool:
    """Connect to the agent and set up its entities."""
    client = client_for(hass, dict(entry.data))
    try:
        info = await client.info()
    except HostvaneAuthError as err:
        raise ConfigEntryAuthFailed(str(err)) from err
    except HostvaneError as err:
        raise ConfigEntryNotReady(str(err)) from err

    interval = entry.options.get(CONF_SCAN_INTERVAL, DEFAULT_SCAN_INTERVAL)
    coordinator = HostvaneCoordinator(hass, entry, client, info, interval)
    await coordinator.async_config_entry_first_refresh()
    entry.runtime_data = coordinator
    entry.async_on_unload(entry.add_update_listener(_options_updated))
    await hass.config_entries.async_forward_entry_setups(entry, PLATFORMS)
    return True


async def _options_updated(hass: HomeAssistant, entry: HostvaneConfigEntry) -> None:
    """A new poll interval takes effect at once, without a reload."""
    coordinator = entry.runtime_data
    seconds = entry.options.get(CONF_SCAN_INTERVAL, DEFAULT_SCAN_INTERVAL)
    coordinator.update_interval = timedelta(seconds=seconds)
    await coordinator.async_request_refresh()


async def async_unload_entry(hass: HomeAssistant, entry: HostvaneConfigEntry) -> bool:
    """Unload a config entry."""
    return await hass.config_entries.async_unload_platforms(entry, PLATFORMS)
