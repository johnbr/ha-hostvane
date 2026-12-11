"""Base entity and helpers shared by the platforms."""

from __future__ import annotations

from collections.abc import Callable
from typing import Any

from homeassistant.helpers.device_registry import DeviceInfo
from homeassistant.helpers.update_coordinator import CoordinatorEntity

from .const import DOMAIN
from .coordinator import HostvaneCoordinator, short_name

Data = dict[str, Any]


def get(*path: str) -> Callable[[Data], Any]:
    """Read a nested key from the metrics payload; None if any level is missing."""

    def fn(d: Data) -> Any:
        v: Any = d
        for p in path:
            if not isinstance(v, dict):
                return None
            v = v.get(p)
        return v

    return fn


def device_info(coordinator: HostvaneCoordinator) -> DeviceInfo:
    """One device per host."""
    info = coordinator.info
    hw = info.get("hardware") or {}
    return DeviceInfo(
        identifiers={(DOMAIN, coordinator.host_id)},
        name=short_name(info.get("hostname", "")),
        manufacturer=hw.get("vendor"),
        model=hw.get("product") or (info.get("os") or {}).get("pretty_name"),
        sw_version=info.get("kernel"),
    )


class HostvaneEntity(CoordinatorEntity[HostvaneCoordinator]):
    """Common base: naming and device."""

    _attr_has_entity_name = True

    def __init__(self, coordinator: HostvaneCoordinator, key: str) -> None:
        """Bind to the coordinator."""
        super().__init__(coordinator)
        self._attr_unique_id = f"{coordinator.host_id}_{key}"
        self._attr_device_info = device_info(coordinator)
