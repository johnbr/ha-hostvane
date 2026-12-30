"""Binary sensors for one host: hung tasks, services, clock, disks, packages."""

from __future__ import annotations

from collections.abc import Callable
from dataclasses import dataclass
from typing import Any

from homeassistant.components.binary_sensor import (
    BinarySensorDeviceClass,
    BinarySensorEntity,
    BinarySensorEntityDescription,
)
from homeassistant.core import HomeAssistant, callback
from homeassistant.helpers.entity_platform import AddConfigEntryEntitiesCallback

from .coordinator import HostvaneConfigEntry, HostvaneCoordinator
from .entity import Data, HostvaneEntity, get


@dataclass(frozen=True, kw_only=True)
class HostvaneBinaryDescription(BinarySensorEntityDescription):
    """A binary sensor and where its value comes from."""

    value_fn: Callable[[Data], bool | None]
    exists_fn: Callable[[Data], bool]
    attrs_fn: Callable[[Data], dict[str, Any] | None] | None = None


def _hung(d: Data) -> bool | None:
    hung = get("processes", "hung")(d)
    return None if hung is None else bool(hung)


def _not_running(d: Data) -> list[dict[str, Any]]:
    return [
        {"name": s.get("name"), "state": s.get("state")}
        for s in get("services", "services")(d) or []
        if isinstance(s, dict) and s.get("state") != "running"
    ]


def _clock_problem(d: Data) -> bool | None:
    synced = get("clock", "synced")(d)
    return None if synced is None else not synced


def _smart_disks(d: Data) -> list[dict[str, Any]] | None:
    smart = get("smart")(d)
    if not isinstance(smart, dict):
        return None
    return [x for x in smart.get("disks") or [] if isinstance(x, dict)]


def _unhealthy(d: Data) -> list[dict[str, Any]]:
    return [
        {"name": x.get("name"), "status": x.get("status"), "reasons": x.get("reasons")}
        for x in _smart_disks(d) or []
        if x.get("status") in ("warn", "fail")
    ]


def _installing(d: Data) -> bool | None:
    packages = get("packages")(d)
    # With an error (a log the agent may not read) there is no answer.
    if not isinstance(packages, dict) or packages.get("error"):
        return None
    return bool(packages.get("active"))


def _package_run(d: Data) -> dict[str, Any]:
    p = get("packages")(d) or {}
    return {
        "manager": p.get("manager"),
        "done": p.get("done"),
        "total": p.get("total"),
        "current": [c.get("name") for c in p.get("current") or []],
    }


HOST_BINARY: tuple[HostvaneBinaryDescription, ...] = (
    HostvaneBinaryDescription(
        key="hung_tasks",
        translation_key="hung_tasks",
        device_class=BinarySensorDeviceClass.PROBLEM,
        value_fn=_hung,
        exists_fn=lambda d: get("processes")(d) is not None,
        attrs_fn=lambda d: {"tasks": get("processes", "hung")(d) or []},
    ),
    HostvaneBinaryDescription(
        key="services",
        translation_key="services",
        device_class=BinarySensorDeviceClass.PROBLEM,
        value_fn=lambda d: (
            None if get("services")(d) is None else bool(_not_running(d))
        ),
        exists_fn=lambda d: get("services")(d) is not None,
        attrs_fn=lambda d: {"not_running": _not_running(d)},
    ),
    HostvaneBinaryDescription(
        key="disk_health",
        translation_key="disk_health",
        device_class=BinarySensorDeviceClass.PROBLEM,
        value_fn=lambda d: None if _smart_disks(d) is None else bool(_unhealthy(d)),
        # Only once `hostvane smart` has found a disk to check.
        exists_fn=lambda d: bool(_smart_disks(d)),
        attrs_fn=lambda d: {"disks": _unhealthy(d)},
    ),
    HostvaneBinaryDescription(
        key="clock",
        translation_key="clock",
        device_class=BinarySensorDeviceClass.PROBLEM,
        value_fn=_clock_problem,
        exists_fn=lambda d: get("clock")(d) is not None,
    ),
    HostvaneBinaryDescription(
        key="installing_packages",
        translation_key="installing_packages",
        device_class=BinarySensorDeviceClass.RUNNING,
        value_fn=_installing,
        exists_fn=lambda d: _installing(d) is not None,
        attrs_fn=_package_run,
    ),
)


def _ups_description(uid: str) -> HostvaneBinaryDescription:
    def ups(d: Data) -> dict[str, Any] | None:
        for x in get("ups")(d) or []:
            if isinstance(x, dict) and x.get("id") == uid:
                return x
        return None

    return HostvaneBinaryDescription(
        key=f"ups_{uid}_problem",
        translation_key="ups_problem",
        device_class=BinarySensorDeviceClass.PROBLEM,
        value_fn=lambda d: None if (x := ups(d)) is None else bool(x.get("problems")),
        exists_fn=lambda _d: True,
        attrs_fn=lambda d: {"problems": (ups(d) or {}).get("problems") or []},
    )


def _service_description(name: str) -> HostvaneBinaryDescription:
    def state(d: Data) -> str | None:
        for s in get("services", "services")(d) or []:
            if isinstance(s, dict) and s.get("name") == name:
                return s.get("state")
        return None

    return HostvaneBinaryDescription(
        key=f"service_{name}",
        translation_key="service",
        device_class=BinarySensorDeviceClass.RUNNING,
        value_fn=lambda d: None if (st := state(d)) is None else st == "running",
        exists_fn=lambda _d: True,
        attrs_fn=lambda d: {"service_state": state(d)},
        entity_registry_enabled_default=False,
    )


def _new_entities(
    coordinator: HostvaneCoordinator, data: Data, seen: set[str]
) -> list[BinarySensorEntity]:
    out: list[BinarySensorEntity] = []

    def add(
        desc: HostvaneBinaryDescription, placeholders: dict[str, str] | None = None
    ) -> None:
        if desc.key not in seen and desc.exists_fn(data):
            seen.add(desc.key)
            out.append(HostvaneBinarySensor(coordinator, desc, placeholders))

    for desc in HOST_BINARY:
        add(desc)
    for s in get("services", "services")(data) or []:
        if isinstance(s, dict) and s.get("name"):
            add(_service_description(s["name"]), {"name": s["name"]})
    for x in get("ups")(data) or []:
        if isinstance(x, dict) and x.get("id"):
            add(
                _ups_description(x["id"]),
                {"name": str(x.get("model") or x.get("name") or "UPS")},
            )
    return out


async def async_setup_entry(
    hass: HomeAssistant,
    entry: HostvaneConfigEntry,
    async_add_entities: AddConfigEntryEntitiesCallback,
) -> None:
    """Create the host's binary sensors, and more as services appear."""
    coordinator = entry.runtime_data
    seen: set[str] = set()
    async_add_entities(_new_entities(coordinator, coordinator.data or {}, seen))

    @callback
    def _add_new() -> None:
        if not (coordinator.last_update_success and coordinator.data):
            return
        if new := _new_entities(coordinator, coordinator.data, seen):
            async_add_entities(new)

    entry.async_on_unload(coordinator.async_add_listener(_add_new))


class HostvaneBinarySensor(HostvaneEntity, BinarySensorEntity):
    """A yes/no reading from the metrics payload."""

    entity_description: HostvaneBinaryDescription
    # Lists that change with every hang, service flap or package; the state is
    # what history needs.
    _unrecorded_attributes = frozenset(
        {"tasks", "not_running", "disks", "manager", "done", "total", "current"}
    )

    def __init__(
        self,
        coordinator: HostvaneCoordinator,
        description: HostvaneBinaryDescription,
        placeholders: dict[str, str] | None = None,
    ) -> None:
        """Bind the description and take the first value."""
        super().__init__(coordinator, description.key)
        self.entity_description = description
        if placeholders:
            self._attr_translation_placeholders = placeholders
        self._update_value()

    def _update_value(self) -> None:
        data = self.coordinator.data or {}
        self._attr_is_on = self.entity_description.value_fn(data)
        if self.entity_description.attrs_fn is not None:
            self._attr_extra_state_attributes = self.entity_description.attrs_fn(data)

    @property
    def available(self) -> bool:
        """Unavailable when the host is unreachable or the reading is missing."""
        return super().available and self._attr_is_on is not None

    @callback
    def _handle_coordinator_update(self) -> None:
        if self.coordinator.last_update_success:
            self._update_value()
        super()._handle_coordinator_update()
