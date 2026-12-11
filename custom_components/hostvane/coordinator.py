"""Polls one agent."""

from __future__ import annotations

import logging
from datetime import timedelta
from typing import Any

from homeassistant.config_entries import ConfigEntry
from homeassistant.core import HomeAssistant
from homeassistant.exceptions import ConfigEntryAuthFailed
from homeassistant.helpers import device_registry as dr
from homeassistant.helpers.update_coordinator import DataUpdateCoordinator, UpdateFailed

from .api import HostvaneAuthError, HostvaneClient, HostvaneError
from .const import DOMAIN

_LOGGER = logging.getLogger(__name__)

type HostvaneConfigEntry = ConfigEntry[HostvaneCoordinator]


def short_name(hostname: str) -> str:
    """`norm.example.net` → `norm`, so entity ids stay short."""
    return hostname.split(".", 1)[0] or hostname


class HostvaneCoordinator(DataUpdateCoordinator[dict[str, Any]]):
    """Fetches /v1/metrics every poll and /v1/info when the host reboots."""

    config_entry: HostvaneConfigEntry

    def __init__(
        self,
        hass: HomeAssistant,
        entry: HostvaneConfigEntry,
        client: HostvaneClient,
        info: dict[str, Any],
        interval: int,
    ) -> None:
        """Start from the info read during setup."""
        self.client = client
        self.info = info
        self.host_id: str = info["host_id"]
        super().__init__(
            hass,
            _LOGGER,
            config_entry=entry,
            name=f"{DOMAIN} {short_name(info.get('hostname', ''))}",
            update_interval=timedelta(seconds=interval),
        )

    @property
    def window(self) -> int:
        """Average rates over exactly one poll interval, so nothing aliases."""
        assert self.update_interval is not None
        return int(self.update_interval.total_seconds())

    async def _async_update_data(self) -> dict[str, Any]:
        try:
            data = await self.client.metrics(self.window)
            if data.get("host_id") != self.host_id:
                # Another machine now answers at this address.
                raise UpdateFailed(
                    f"a different host ({data.get('host_id')}) answers here; "
                    "reconfigure the entry if it moved"
                )
            if data.get("boot_id") != self.info.get("boot_id"):
                await self._refresh_info()
        except HostvaneAuthError as err:
            raise ConfigEntryAuthFailed(str(err)) from err
        except HostvaneError as err:
            raise UpdateFailed(str(err)) from err
        return data

    async def _refresh_info(self) -> None:
        """The host rebooted: the kernel (and maybe hardware) may have changed."""
        self.info = await self.client.info()
        dr.async_get(self.hass).async_get_or_create(
            config_entry_id=self.config_entry.entry_id,
            identifiers={(DOMAIN, self.host_id)},
            sw_version=self.info.get("kernel"),
        )
