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
    UnitOfElectricPotential,
    UnitOfFrequency,
    UnitOfInformation,
    UnitOfPower,
    UnitOfTemperature,
    UnitOfTime,
)
from homeassistant.core import HomeAssistant, callback
from homeassistant.helpers.entity_platform import AddConfigEntryEntitiesCallback
from homeassistant.util import dt as dt_util

from .const import STATES
from .coordinator import HostvaneConfigEntry, HostvaneCoordinator
from .entity import Data, HostvaneEntity, get

_get = get


@dataclass(frozen=True, kw_only=True)
class HostvaneSensorDescription(SensorEntityDescription):
    """A sensor and where its value comes from."""

    value_fn: Callable[[Data], Any]
    exists_fn: Callable[[Data], bool] = lambda _d: True
    # Rates are absent for one poll after the agent starts or the host
    # resumes; keep showing the last value instead of going unavailable.
    hold_missing: bool = False
    # Extra state attributes. Every key used here must be listed in
    # HostvaneSensor._unrecorded_attributes: process lists change on every
    # poll and would fill the recorder.
    attrs_fn: Callable[[Data], dict[str, Any] | None] | None = None


def _rate(
    key: str, value_fn: Callable[[Data], Any], **kw: Any
) -> HostvaneSensorDescription:
    return HostvaneSensorDescription(
        key=key,
        translation_key=kw.pop("translation_key", key),
        value_fn=value_fn,
        native_unit_of_measurement=UnitOfDataRate.BYTES_PER_SECOND,
        suggested_unit_of_measurement=kw.pop(
            "suggested_unit_of_measurement", UnitOfDataRate.MEGABYTES_PER_SECOND
        ),
        device_class=SensorDeviceClass.DATA_RATE,
        state_class=SensorStateClass.MEASUREMENT,
        suggested_display_precision=2,
        hold_missing=True,
        **kw,
    )


def _bytes(
    key: str, value_fn: Callable[[Data], Any], **kw: Any
) -> HostvaneSensorDescription:
    return HostvaneSensorDescription(
        key=key,
        translation_key=kw.pop("translation_key", key),
        value_fn=value_fn,
        native_unit_of_measurement=UnitOfInformation.BYTES,
        suggested_unit_of_measurement=kw.pop(
            "suggested_unit_of_measurement", UnitOfInformation.GIBIBYTES
        ),
        device_class=SensorDeviceClass.DATA_SIZE,
        state_class=SensorStateClass.MEASUREMENT,
        suggested_display_precision=2,
        **kw,
    )


def _count(
    key: str, value_fn: Callable[[Data], Any], **kw: Any
) -> HostvaneSensorDescription:
    return HostvaneSensorDescription(
        key=key,
        translation_key=kw.pop("translation_key", key),
        value_fn=value_fn,
        state_class=kw.pop("state_class", SensorStateClass.MEASUREMENT),
        **kw,
    )


def _has(*path: str) -> Callable[[Data], bool]:
    return lambda d: _get(*path)(d) is not None


def _top(kind: str, field: str) -> Callable[[Data], Any]:
    def fn(d: Data) -> Any:
        top = _get("processes", kind)(d) or []
        return top[0].get(field) if top and isinstance(top[0], dict) else None

    return fn


def _top_attrs(kind: str) -> Callable[[Data], dict[str, Any] | None]:
    """The leader's name, pid and user, then the whole top list."""

    def fn(d: Data) -> dict[str, Any] | None:
        top = [p for p in _get("processes", kind)(d) or [] if isinstance(p, dict)]
        if not top:
            return None
        lead = top[0]
        return {
            "process": lead.get("name"),
            "pid": lead.get("pid"),
            "user": lead.get("user"),
            # A group of short-lived processes: the parent that ran them.
            **({"via": lead["via"]} if lead.get("via") else {}),
            "processes": [
                {
                    k: p.get(k)
                    for k in (
                        "name",
                        "pid",
                        "user",
                        "cpu",
                        "memory",
                        "state",
                        "via",
                        "count",
                    )
                    if k in p or k not in ("via", "count")
                }
                for p in top
            ],
        }

    return fn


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
        suggested_display_precision=kw.pop("suggested_display_precision", 1),
        **kw,
    )


def _boot_time(d: Data) -> Any:
    ts = _get("uptime", "boot_time")(d)
    return dt_util.utc_from_timestamp(ts) if isinstance(ts, (int, float)) else None


HOST_SENSORS: tuple[HostvaneSensorDescription, ...] = (
    _pct("cpu_usage", value_fn=_get("cpu", "usage"), hold_missing=True),
    # The highest 10-s reading within each poll: bursts a 1-min average hides.
    _pct(
        "cpu_peak",
        value_fn=lambda d: d.get("cpu_peak"),
        exists_fn=lambda d: "cpu_peak" in d,
        hold_missing=True,
    ),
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
        entity_registry_enabled_default=False,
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
    # Pressure stall information. Absent until the host runs a kernel with
    # PSI enabled; added then without a reload.
    *(
        _pct(
            f"pressure_{res}{'' if kind == 'some' else '_full'}",
            value_fn=_get("pressure", res, kind),
            exists_fn=_has("pressure"),
            hold_missing=True,
            entity_registry_enabled_default=kind == "some",
            suggested_display_precision=2,
        )
        for res in ("cpu", "memory", "io")
        for kind in ("some", "full")
    ),
    _rate(
        "swap_in",
        _get("vm", "swap_in_bytes_per_s"),
        exists_fn=lambda d: bool(_get("memory", "swap_total")(d)) and _has("vm")(d),
        suggested_unit_of_measurement=UnitOfDataRate.KIBIBYTES_PER_SECOND,
        entity_registry_enabled_default=False,
    ),
    _rate(
        "swap_out",
        _get("vm", "swap_out_bytes_per_s"),
        exists_fn=lambda d: bool(_get("memory", "swap_total")(d)) and _has("vm")(d),
        suggested_unit_of_measurement=UnitOfDataRate.KIBIBYTES_PER_SECOND,
        entity_registry_enabled_default=False,
    ),
    _count(
        "oom_kills",
        _get("vm", "oom_kills"),
        exists_fn=_has("vm"),
        state_class=SensorStateClass.TOTAL_INCREASING,
    ),
    _count("processes", _get("processes", "total"), exists_fn=_has("processes")),
    _count(
        "tasks_running",
        _get("processes", "running"),
        exists_fn=_has("processes"),
        entity_registry_enabled_default=False,
    ),
    _count("tasks_blocked", _get("processes", "blocked"), exists_fn=_has("processes")),
    _count(
        "zombies",
        _get("processes", "zombie"),
        exists_fn=_has("processes"),
        entity_registry_enabled_default=False,
    ),
    _pct(
        "top_cpu_process",
        value_fn=_top("top_cpu", "cpu"),
        exists_fn=_has("processes"),
        attrs_fn=_top_attrs("top_cpu"),
        hold_missing=True,
    ),
    _bytes(
        "top_memory_process",
        _top("top_memory", "memory"),
        exists_fn=_has("processes"),
        attrs_fn=_top_attrs("top_memory"),
        suggested_unit_of_measurement=UnitOfInformation.MEBIBYTES,
    ),
    HostvaneSensorDescription(
        key="clock_offset",
        translation_key="clock_offset",
        value_fn=_get("clock", "offset_ms"),
        exists_fn=_has("clock"),
        native_unit_of_measurement=UnitOfTime.MILLISECONDS,
        device_class=SensorDeviceClass.DURATION,
        state_class=SensorStateClass.MEASUREMENT,
        suggested_display_precision=3,
        entity_category=EntityCategory.DIAGNOSTIC,
        entity_registry_enabled_default=False,
    ),
    HostvaneSensorDescription(
        key="clock_max_error",
        translation_key="clock_max_error",
        value_fn=_get("clock", "max_error_ms"),
        exists_fn=_has("clock"),
        native_unit_of_measurement=UnitOfTime.MILLISECONDS,
        device_class=SensorDeviceClass.DURATION,
        state_class=SensorStateClass.MEASUREMENT,
        suggested_display_precision=1,
        entity_category=EntityCategory.DIAGNOSTIC,
        entity_registry_enabled_default=False,
    ),
    _pct(
        "open_files",
        value_fn=_get("kernel", "open_files_percent"),
        exists_fn=_has("kernel", "open_files_percent"),
        entity_category=EntityCategory.DIAGNOSTIC,
        entity_registry_enabled_default=False,
        suggested_display_precision=2,
    ),
    _pct(
        "conntrack",
        value_fn=_get("kernel", "conntrack_percent"),
        exists_fn=_has("kernel", "conntrack_percent"),
        entity_category=EntityCategory.DIAGNOSTIC,
        entity_registry_enabled_default=False,
        suggested_display_precision=2,
    ),
    _count(
        "memory_errors_corrected",
        _get("kernel", "memory_errors_corrected"),
        exists_fn=_has("kernel", "memory_errors_corrected"),
        state_class=SensorStateClass.TOTAL_INCREASING,
        entity_category=EntityCategory.DIAGNOSTIC,
    ),
    _count(
        "memory_errors_uncorrected",
        _get("kernel", "memory_errors_uncorrected"),
        exists_fn=_has("kernel", "memory_errors_uncorrected"),
        state_class=SensorStateClass.TOTAL_INCREASING,
        entity_category=EntityCategory.DIAGNOSTIC,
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


def _finder(
    section: str, field: str, value: str
) -> Callable[[str], Callable[[Data], Any]]:
    """`get(name)` reads `name` from the item of `section` whose `field` is `value`."""

    def get(name: str) -> Callable[[Data], Any]:
        def fn(d: Data) -> Any:
            for item in d.get(section) or []:
                if isinstance(item, dict) and item.get(field) == value:
                    v: Any = item
                    for p in name.split("."):
                        v = v.get(p) if isinstance(v, dict) else None
                    return v
            return None

        return fn

    return get


def _disk_sensors(name: str) -> list[HostvaneSensorDescription]:
    g = _finder("disks", "name", name)
    return [
        # Off by default: a host has many block devices (every md and dm
        # device too), and each would write a row per poll. Enable the
        # ones worth watching.
        _pct(
            f"disk_{name}_busy",
            translation_key="block_busy",
            value_fn=g("busy_percent"),
            hold_missing=True,
            entity_registry_enabled_default=False,
        ),
        _rate(
            f"disk_{name}_read",
            g("read_bytes_per_s"),
            translation_key="block_read",
            entity_registry_enabled_default=False,
        ),
        _rate(
            f"disk_{name}_write",
            g("write_bytes_per_s"),
            translation_key="block_write",
            entity_registry_enabled_default=False,
        ),
    ]


SMART_STATES = ["ok", "warn", "fail", "unknown"]


def _smart_disk(name: str) -> Callable[[Data], Data | None]:
    def fn(d: Data) -> Data | None:
        for item in (d.get("smart") or {}).get("disks") or []:
            if isinstance(item, dict) and item.get("name") == name:
                return item
        return None

    return fn


def _smart_sensors(name: str) -> list[HostvaneSensorDescription]:
    disk = _smart_disk(name)

    def attrs(d: Data) -> dict[str, Any] | None:
        x = disk(d)
        if x is None:
            return None
        test = x.get("self_test") or {}
        return {
            "model": x.get("model"),
            "kind": x.get("kind"),
            "reasons": x.get("reasons") or [],
            "power_on_hours": x.get("power_on_hours"),
            "wear_percent": x.get("wear_percent"),
            "last_self_test": test.get("status"),
            "asleep": bool(x.get("standby")),
        }

    return [
        # SMART checks run every half hour by default and the verdict
        # rarely moves, so this costs next to nothing in the recorder.
        HostvaneSensorDescription(
            key=f"smart_{name}_health",
            translation_key="disk_health",
            value_fn=lambda d: (x := disk(d)) and x.get("status"),
            device_class=SensorDeviceClass.ENUM,
            options=SMART_STATES,
            attrs_fn=attrs,
        ),
        HostvaneSensorDescription(
            key=f"smart_{name}_temperature",
            translation_key="disk_temperature",
            value_fn=lambda d: (x := disk(d)) and x.get("temperature"),
            native_unit_of_measurement=UnitOfTemperature.CELSIUS,
            device_class=SensorDeviceClass.TEMPERATURE,
            state_class=SensorStateClass.MEASUREMENT,
            suggested_display_precision=0,
            entity_registry_enabled_default=False,
        ),
    ]


def _cgroup_sensors(cid: str) -> list[HostvaneSensorDescription]:
    g = _finder("cgroups", "id", cid)
    return [
        _pct(
            f"cgroup_{cid}_cpu",
            translation_key="cgroup_cpu",
            value_fn=g("cpu_percent"),
            hold_missing=True,
        ),
        _bytes(f"cgroup_{cid}_memory", g("memory"), translation_key="cgroup_memory"),
        _pct(
            f"cgroup_{cid}_memory_pressure",
            translation_key="cgroup_memory_pressure",
            value_fn=g("pressure.memory.some"),
            hold_missing=True,
            entity_registry_enabled_default=False,
            suggested_display_precision=2,
        ),
    ]


def _gpu_sensors(gid: str) -> list[HostvaneSensorDescription]:
    g = _finder("gpus", "id", gid)
    return [
        _pct(
            f"gpu_{gid}_utilization",
            translation_key="gpu_utilization",
            value_fn=g("utilization"),
        ),
        _pct(
            f"gpu_{gid}_memory",
            translation_key="gpu_memory",
            value_fn=g("memory_percent"),
        ),
        HostvaneSensorDescription(
            key=f"gpu_{gid}_temperature",
            translation_key="gpu_temperature",
            value_fn=g("temperature"),
            native_unit_of_measurement=UnitOfTemperature.CELSIUS,
            device_class=SensorDeviceClass.TEMPERATURE,
            state_class=SensorStateClass.MEASUREMENT,
            suggested_display_precision=0,
        ),
        HostvaneSensorDescription(
            key=f"gpu_{gid}_power",
            translation_key="gpu_power",
            value_fn=g("power"),
            native_unit_of_measurement=UnitOfPower.WATT,
            device_class=SensorDeviceClass.POWER,
            state_class=SensorStateClass.MEASUREMENT,
            suggested_display_precision=1,
        ),
    ]


UPS_STATES = ["online", "on_battery", "low_battery", "offline", "unknown"]


def _ups_sensors(uid: str) -> list[HostvaneSensorDescription]:
    u = _finder("ups", "id", uid)

    def attrs(d: Data) -> dict[str, Any] | None:
        if u("name")(d) is None:
            return None
        return {
            "model": u("model")(d),
            "flags": u("flags")(d) or [],
            "problems": u("problems")(d) or [],
            "test_result": u("test_result")(d),
        }

    def volts(key: str, field: str, *, enabled: bool) -> HostvaneSensorDescription:
        return HostvaneSensorDescription(
            key=f"ups_{uid}_{key}",
            translation_key=f"ups_{key}",
            value_fn=u(field),
            native_unit_of_measurement=UnitOfElectricPotential.VOLT,
            device_class=SensorDeviceClass.VOLTAGE,
            state_class=SensorStateClass.MEASUREMENT,
            suggested_display_precision=1,
            entity_registry_enabled_default=enabled,
        )

    return [
        HostvaneSensorDescription(
            key=f"ups_{uid}_status",
            translation_key="ups_status",
            value_fn=u("status"),
            device_class=SensorDeviceClass.ENUM,
            options=UPS_STATES,
            attrs_fn=attrs,
        ),
        HostvaneSensorDescription(
            key=f"ups_{uid}_battery_charge",
            translation_key="ups_battery_charge",
            value_fn=u("charge"),
            native_unit_of_measurement=PERCENTAGE,
            device_class=SensorDeviceClass.BATTERY,
            state_class=SensorStateClass.MEASUREMENT,
            suggested_display_precision=0,
        ),
        HostvaneSensorDescription(
            key=f"ups_{uid}_runtime",
            translation_key="ups_runtime",
            value_fn=u("runtime"),
            native_unit_of_measurement=UnitOfTime.SECONDS,
            suggested_unit_of_measurement=UnitOfTime.MINUTES,
            device_class=SensorDeviceClass.DURATION,
            state_class=SensorStateClass.MEASUREMENT,
            suggested_display_precision=0,
        ),
        _pct(
            f"ups_{uid}_load",
            translation_key="ups_load",
            value_fn=u("load"),
            suggested_display_precision=0,
        ),
        HostvaneSensorDescription(
            key=f"ups_{uid}_power",
            translation_key="ups_power",
            value_fn=u("power"),
            native_unit_of_measurement=UnitOfPower.WATT,
            device_class=SensorDeviceClass.POWER,
            state_class=SensorStateClass.MEASUREMENT,
            suggested_display_precision=0,
        ),
        volts("input_voltage", "input_voltage", enabled=True),
        volts("output_voltage", "output_voltage", enabled=False),
        volts("battery_voltage", "battery_voltage", enabled=False),
        HostvaneSensorDescription(
            key=f"ups_{uid}_input_frequency",
            translation_key="ups_input_frequency",
            value_fn=u("input_frequency"),
            native_unit_of_measurement=UnitOfFrequency.HERTZ,
            device_class=SensorDeviceClass.FREQUENCY,
            state_class=SensorStateClass.MEASUREMENT,
            suggested_display_precision=1,
            entity_registry_enabled_default=False,
        ),
    ]


def ups_label(ups: Data) -> str:
    """The UPS's model if NUT knows it, else its NUT name."""
    return str(ups.get("model") or ups.get("name") or "UPS")


def gpu_label(gpu: Data) -> str:
    """`NVIDIA GeForce RTX 3050` → `RTX 3050`: short enough for entity names."""
    name = str(gpu.get("name") or gpu.get("id") or "GPU")
    for prefix in ("NVIDIA ", "GeForce ", "AMD ", "Radeon "):
        name = name.removeprefix(prefix)
    return name or "GPU"


def _item_entities(
    coordinator: HostvaneCoordinator, data: Data, seen: set[str]
) -> list[SensorEntity]:
    """Entities for host readings, filesystems, interfaces, sensors, disks,
    cgroups and GPUs not created yet."""
    out: list[SensorEntity] = []

    def add(
        desc: HostvaneSensorDescription, placeholders: dict[str, str] | None = None
    ) -> None:
        if desc.key not in seen:
            seen.add(desc.key)
            out.append(HostvaneSensor(coordinator, desc, placeholders))

    for desc in HOST_SENSORS:
        if desc.exists_fn(data):
            add(desc)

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
    for d in data.get("disks") or []:
        if isinstance(d, dict) and d.get("name"):
            for desc in _disk_sensors(d["name"]):
                add(desc, {"name": d["name"]})
    for x in (data.get("smart") or {}).get("disks") or []:
        if isinstance(x, dict) and x.get("name"):
            for desc in _smart_sensors(x["name"]):
                add(desc, {"name": x["name"]})
    for c in data.get("cgroups") or []:
        if isinstance(c, dict) and c.get("id"):
            for desc in _cgroup_sensors(c["id"]):
                add(desc, {"name": c.get("path") or c["id"]})
    for g in data.get("gpus") or []:
        if isinstance(g, dict) and g.get("id"):
            for desc in _gpu_sensors(g["id"]):
                # An integrated GPU has no memory or temperature of its own.
                if (
                    desc.translation_key == "gpu_utilization"
                    or desc.value_fn(data) is not None
                ):
                    add(desc, {"name": gpu_label(g)})
    for x in data.get("ups") or []:
        if isinstance(x, dict) and x.get("id"):
            for desc in _ups_sensors(x["id"]):
                # A missing optional reading (a UPS without input voltage)
                # creates no entity.
                if (
                    desc.translation_key
                    in (
                        "ups_status",
                        "ups_battery_charge",
                    )
                    or desc.value_fn(data) is not None
                ):
                    add(desc, {"name": ups_label(x)})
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
    entities += _item_entities(coordinator, data, seen)
    async_add_entities(entities)

    @callback
    def _add_new() -> None:
        if not (coordinator.last_update_success and coordinator.data):
            return
        if new := _item_entities(coordinator, coordinator.data, seen):
            async_add_entities(new)

    entry.async_on_unload(coordinator.async_add_listener(_add_new))


class HostvaneSensor(HostvaneEntity, SensorEntity):
    """A reading from the metrics payload."""

    entity_description: HostvaneSensorDescription
    _unrecorded_attributes = frozenset({"process", "pid", "user", "processes"})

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
        data = self.coordinator.data or {}
        desc = self.entity_description
        value = desc.value_fn(data)
        if value is None and desc.hold_missing:
            return
        self._attr_native_value = value
        if desc.attrs_fn is not None:
            self._attr_extra_state_attributes = desc.attrs_fn(data)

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
