"""Sensors for one host."""

from __future__ import annotations

from collections.abc import Callable
from dataclasses import dataclass
from typing import Any, ClassVar

from homeassistant.components.sensor import (
    SensorDeviceClass,
    SensorEntity,
    SensorEntityDescription,
    SensorStateClass,
)
from homeassistant.const import (
    PERCENTAGE,
    EntityCategory,
    UnitOfDataRate,
    UnitOfInformation,
    UnitOfTemperature,
)
from homeassistant.core import HomeAssistant, callback
from homeassistant.helpers.device_registry import DeviceInfo
from homeassistant.helpers.entity_platform import AddConfigEntryEntitiesCallback
from homeassistant.helpers.update_coordinator import CoordinatorEntity
from homeassistant.util import dt as dt_util

from .const import DOMAIN, STATES
from .coordinator import HostvaneConfigEntry, HostvaneCoordinator, short_name

Data = dict[str, Any]


@dataclass(frozen=True, kw_only=True)
class HostvaneSensorDescription(SensorEntityDescription):
    """A sensor and where its value comes from."""

    value_fn: Callable[[Data], Any]
    exists_fn: Callable[[Data], bool] = lambda _d: True
    # Rates are absent for one poll after the agent starts or the host
    # resumes; keep showing the last value instead of going unavailable.
    hold_missing: bool = False


def _get(*path: str) -> Callable[[Data], Any]:
    def fn(d: Data) -> Any:
        v: Any = d
        for p in path:
            if not isinstance(v, dict):
                return None
            v = v.get(p)
        return v

    return fn


def _pct(key: str, **kw: Any) -> HostvaneSensorDescription:
    return HostvaneSensorDescription(
        key=key,
        translation_key=kw.pop("translation_key", key),
        native_unit_of_measurement=PERCENTAGE,
        state_class=SensorStateClass.MEASUREMENT,
        suggested_display_precision=1,
        **kw,
    )


def _boot_time(d: Data) -> Any:
    ts = _get("uptime", "boot_time")(d)
    return dt_util.utc_from_timestamp(ts) if isinstance(ts, (int, float)) else None


HOST_SENSORS: tuple[HostvaneSensorDescription, ...] = (
    _pct("cpu_usage", value_fn=_get("cpu", "usage"), hold_missing=True),
    _pct("cpu_iowait", value_fn=_get("cpu", "iowait"), hold_missing=True),
    _pct(
        "cpu_user",
        value_fn=_get("cpu", "user"),
        hold_missing=True,
        entity_registry_enabled_default=False,
    ),
    _pct(
        "cpu_system",
        value_fn=_get("cpu", "system"),
        hold_missing=True,
        entity_registry_enabled_default=False,
    ),
    _pct(
        "cpu_steal",
        value_fn=_get("cpu", "steal"),
        hold_missing=True,
        entity_registry_enabled_default=False,
    ),
    HostvaneSensorDescription(
        key="load_1m",
        translation_key="load_1m",
        value_fn=_get("load", "1m"),
        state_class=SensorStateClass.MEASUREMENT,
        suggested_display_precision=2,
    ),
    HostvaneSensorDescription(
        key="load_5m",
        translation_key="load_5m",
        value_fn=_get("load", "5m"),
        state_class=SensorStateClass.MEASUREMENT,
        suggested_display_precision=2,
        entity_registry_enabled_default=False,
    ),
    HostvaneSensorDescription(
        key="load_15m",
        translation_key="load_15m",
        value_fn=_get("load", "15m"),
        state_class=SensorStateClass.MEASUREMENT,
        suggested_display_precision=2,
    ),
    _pct("memory_usage", value_fn=_get("memory", "used_percent")),
    HostvaneSensorDescription(
        key="memory_used",
        translation_key="memory_used",
        value_fn=_get("memory", "used"),
        native_unit_of_measurement=UnitOfInformation.BYTES,
        suggested_unit_of_measurement=UnitOfInformation.GIBIBYTES,
        device_class=SensorDeviceClass.DATA_SIZE,
        state_class=SensorStateClass.MEASUREMENT,
        suggested_display_precision=2,
        entity_registry_enabled_default=False,
    ),
    HostvaneSensorDescription(
        key="memory_available",
        translation_key="memory_available",
        value_fn=_get("memory", "available"),
        native_unit_of_measurement=UnitOfInformation.BYTES,
        suggested_unit_of_measurement=UnitOfInformation.GIBIBYTES,
        device_class=SensorDeviceClass.DATA_SIZE,
        state_class=SensorStateClass.MEASUREMENT,
        suggested_display_precision=2,
        entity_registry_enabled_default=False,
    ),
    _pct(
        "swap_usage",
        value_fn=_get("memory", "swap_used_percent"),
        exists_fn=lambda d: bool(_get("memory", "swap_total")(d)),
    ),
    HostvaneSensorDescription(
        key="boot_time",
        translation_key="boot_time",
        value_fn=_boot_time,
        device_class=SensorDeviceClass.TIMESTAMP,
    ),
)


def _fs_sensors(item: Data) -> list[HostvaneSensorDescription]:
    fid = item["id"]

    def find(d: Data) -> Data | None:
        return next((f for f in d.get("filesystems") or [] if f.get("id") == fid), None)

    return [
        _pct(
            f"fs_{fid}_used",
            translation_key="disk_usage",
            value_fn=lambda d: (f := find(d)) and f.get("used_percent"),
        ),
        HostvaneSensorDescription(
            key=f"fs_{fid}_available",
            translation_key="disk_available",
            value_fn=lambda d: (f := find(d)) and f.get("available"),
            native_unit_of_measurement=UnitOfInformation.BYTES,
            suggested_unit_of_measurement=UnitOfInformation.GIBIBYTES,
            device_class=SensorDeviceClass.DATA_SIZE,
            state_class=SensorStateClass.MEASUREMENT,
            suggested_display_precision=1,
            entity_registry_enabled_default=False,
        ),
    ]


def _net_sensors(item: Data) -> list[HostvaneSensorDescription]:
    name = item["name"]

    def get(field: str) -> Callable[[Data], Any]:
        def fn(d: Data) -> Any:
            n = next((n for n in d.get("network") or [] if n.get("name") == name), None)
            return n.get(field) if n else None

        return fn

    rates = [
        HostvaneSensorDescription(
            key=f"net_{name}_{direction}",
            translation_key=f"net_{label}",
            value_fn=get(f"{direction}_bytes_per_s"),
            native_unit_of_measurement=UnitOfDataRate.BYTES_PER_SECOND,
            suggested_unit_of_measurement=UnitOfDataRate.MEGABITS_PER_SECOND,
            device_class=SensorDeviceClass.DATA_RATE,
            state_class=SensorStateClass.MEASUREMENT,
            suggested_display_precision=2,
            hold_missing=True,
        )
        for direction, label in (("rx", "received"), ("tx", "sent"))
    ]
    counters = [
        HostvaneSensorDescription(
            key=f"net_{name}_{field}",
            translation_key=f"net_{field}",
            value_fn=get(field),
            state_class=SensorStateClass.TOTAL_INCREASING,
            entity_category=EntityCategory.DIAGNOSTIC,
            entity_registry_enabled_default=False,
        )
        for field in ("rx_errors", "tx_errors", "rx_dropped", "tx_dropped")
    ]
    return rates + counters


def _temp_sensor(item: Data) -> HostvaneSensorDescription:
    tid = item["id"]
    cpu = bool(item.get("cpu"))
    return HostvaneSensorDescription(
        key=f"temp_{tid}",
        translation_key="cpu_temperature" if cpu else "temperature",
        value_fn=lambda d: next(
            (
                t.get("celsius")
                for t in d.get("temperatures") or []
                if t.get("id") == tid
            ),
            None,
        ),
        native_unit_of_measurement=UnitOfTemperature.CELSIUS,
        device_class=SensorDeviceClass.TEMPERATURE,
        state_class=SensorStateClass.MEASUREMENT,
        suggested_display_precision=1,
        entity_registry_enabled_default=cpu,
    )


def _item_entities(
    coordinator: HostvaneCoordinator, data: Data, seen: set[str]
) -> list[SensorEntity]:
    """Entities for filesystems, interfaces and sensors not created yet."""
    out: list[SensorEntity] = []

    def add(desc: HostvaneSensorDescription, placeholders: dict[str, str]) -> None:
        if desc.key not in seen:
            seen.add(desc.key)
            out.append(HostvaneSensor(coordinator, desc, placeholders))

    for fs in data.get("filesystems") or []:
        if isinstance(fs, dict) and fs.get("id"):
            for desc in _fs_sensors(fs):
                add(desc, {"name": fs["id"], "mount": fs.get("mount", "")})
    for n in data.get("network") or []:
        if isinstance(n, dict) and n.get("name"):
            for desc in _net_sensors(n):
                add(desc, {"name": n["name"]})
    for t in data.get("temperatures") or []:
        if isinstance(t, dict) and t.get("id"):
            add(
                _temp_sensor(t),
                {"name": f"{t.get('chip', '')} {t.get('label', '')}".strip()},
            )
    return out


async def async_setup_entry(
    hass: HomeAssistant,
    entry: HostvaneConfigEntry,
    async_add_entities: AddConfigEntryEntitiesCallback,
) -> None:
    """Create the host's sensors, and more as new mounts or NICs appear."""
    coordinator = entry.runtime_data
    data = coordinator.data or {}
    seen: set[str] = set()
    entities: list[SensorEntity] = [
        HostvaneStatusSensor(coordinator),
        HostvaneKernelSensor(coordinator),
    ]
    for desc in HOST_SENSORS:
        if desc.exists_fn(data):
            seen.add(desc.key)
            entities.append(HostvaneSensor(coordinator, desc))
    entities += _item_entities(coordinator, data, seen)
    async_add_entities(entities)

    @callback
    def _add_new() -> None:
        if not (coordinator.last_update_success and coordinator.data):
            return
        if new := _item_entities(coordinator, coordinator.data, seen):
            async_add_entities(new)

    entry.async_on_unload(coordinator.async_add_listener(_add_new))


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


class HostvaneSensor(HostvaneEntity, SensorEntity):
    """A reading from the metrics payload."""

    entity_description: HostvaneSensorDescription

    def __init__(
        self,
        coordinator: HostvaneCoordinator,
        description: HostvaneSensorDescription,
        placeholders: dict[str, str] | None = None,
    ) -> None:
        """Bind the description and take the first value."""
        super().__init__(coordinator, description.key)
        self.entity_description = description
        if placeholders:
            self._attr_translation_placeholders = placeholders
        self._update_value()

    def _update_value(self) -> None:
        value = self.entity_description.value_fn(self.coordinator.data or {})
        if value is None and self.entity_description.hold_missing:
            return
        self._attr_native_value = value

    @property
    def available(self) -> bool:
        """Unavailable when the host is unreachable or the reading is missing."""
        return super().available and self._attr_native_value is not None

    @callback
    def _handle_coordinator_update(self) -> None:
        if self.coordinator.last_update_success:
            self._update_value()
        super()._handle_coordinator_update()


class HostvaneStatusSensor(HostvaneEntity, SensorEntity):
    """Online, asleep, rebooting, stopped or offline. Always available, so
    it can say which."""

    _attr_translation_key = "status"
    _attr_device_class = SensorDeviceClass.ENUM
    _attr_options: ClassVar[list[str]] = list(STATES)

    def __init__(self, coordinator: HostvaneCoordinator) -> None:
        """Bind to the coordinator."""
        super().__init__(coordinator, "status")

    @property
    def available(self) -> bool:
        """Always: being unreachable is this sensor's job to report."""
        return True

    @property
    def native_value(self) -> str:
        """The coordinator's view of the host."""
        return self.coordinator.state

    @property
    def extra_state_attributes(self) -> dict[str, Any]:
        """When the host entered this state."""
        return {"since": self.coordinator.state_since.isoformat()}


class HostvaneKernelSensor(HostvaneEntity, SensorEntity):
    """The running kernel release, from /v1/info."""

    _attr_translation_key = "kernel"
    _attr_entity_category = EntityCategory.DIAGNOSTIC

    def __init__(self, coordinator: HostvaneCoordinator) -> None:
        """Bind to the coordinator."""
        super().__init__(coordinator, "kernel")

    @property
    def native_value(self) -> str | None:
        """Refreshed by the coordinator whenever the boot id changes."""
        return self.coordinator.info.get("kernel")
