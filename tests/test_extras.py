"""Processes, hung tasks, pressure, disks, cgroups, GPUs, services, clock."""

from __future__ import annotations

import copy
from datetime import timedelta
from typing import Any
from unittest.mock import AsyncMock

from freezegun.api import FrozenDateTimeFactory
from pytest_homeassistant_custom_component.common import (
    MockConfigEntry,
    async_fire_time_changed,
)

from homeassistant.core import HomeAssistant
from homeassistant.helpers import issue_registry as ir

from custom_components.hostvane.const import DEFAULT_SCAN_INTERVAL, DOMAIN

from .conftest import INFO, METRICS

TOP = [
    {
        "pid": 10,
        "name": "homeassistant (python3.14)",
        "user": "homeassistant",
        "state": "S",
        "cpu": 4.3,
        "memory": 1_300_000_000,
        "threads": 67,
    },
    {
        "pid": 11,
        "name": "go2rtc",
        "user": "go2rtc",
        "state": "S",
        "cpu": 2.0,
        "memory": 70_000_000,
        "threads": 15,
    },
    {
        "pid": 12,
        "name": "cc1plus",
        "user": "portage",
        "state": "R",
        "cpu": 1.5,
        "memory": 300_000_000,
        "threads": 3,
        "via": "ninja",
        "count": 3,
    },
]

EXTRA: dict[str, Any] = {
    "pressure": {
        "cpu": {"some": 1.5, "full": 0.0},
        "memory": {"some": 0.25, "full": 0.1},
        "io": {"some": 3.0, "full": 1.0},
    },
    "vm": {
        "swap_in_bytes_per_s": 0.0,
        "swap_out_bytes_per_s": 4096.0,
        "major_faults_per_s": 1.0,
        "oom_kills": 2,
    },
    "disks": [
        {
            "name": "sda",
            "busy_percent": 12.5,
            "read_bytes_per_s": 1e6,
            "write_bytes_per_s": 0.0,
        }
    ],
    "cgroups": [
        {
            "id": "kubepods",
            "path": "kubepods",
            "cpu_percent": 6.9,
            "memory": 4_300_000_000,
            "memory_max": None,
            "oom_kills": 0,
            "pressure": None,
        }
    ],
    "processes": {
        "total": 470,
        "threads": 1500,
        "running": 3,
        "blocked": 0,
        "zombie": 0,
        "top_cpu": TOP,
        "top_memory": TOP,
        "hung": [],
    },
    "services": {
        "manager": "openrc",
        "services": [
            {"name": "sshd", "state": "running"},
            {"name": "nginx", "state": "running"},
        ],
    },
    "gpus": [
        {
            "id": "gpu0",
            "vendor": "nvidia",
            "name": "NVIDIA GeForce RTX 3050",
            "utilization": 7.0,
            "memory_percent": 22.6,
            "temperature": 52.0,
            "power": 34.8,
        }
    ],
    "clock": {
        "synced": True,
        "offset_ms": 0.0,
        "est_error_ms": 4.0,
        "max_error_ms": 60.0,
    },
    "kernel": {
        "open_files_percent": 0.3,
        "conntrack_percent": 1.2,
        "memory_errors_corrected": 0,
        "memory_errors_uncorrected": 0,
    },
}


INTEL_GPU: dict[str, Any] = {
    "id": "intel0",
    "vendor": "intel",
    "name": "Intel GPU",
    "utilization": 15.1,
    "engines": [
        {"name": "3D", "utilization": 0.0},
        {"name": "Video", "utilization": 15.1},
    ],
    "memory_used": None,
    "memory_total": None,
    "memory_percent": None,
    "temperature": None,
    "power": None,
    "fan": None,
}


def _metrics(**changes: Any) -> dict[str, Any]:
    m = copy.deepcopy(METRICS) | copy.deepcopy(EXTRA)
    m.update(changes)
    return m


async def _setup(
    hass: HomeAssistant, entry: MockConfigEntry, agent: AsyncMock, state: dict[str, Any]
) -> None:
    agent.metrics.side_effect = lambda window: copy.deepcopy(state["metrics"])
    entry.add_to_hass(hass)
    assert await hass.config_entries.async_setup(entry.entry_id)
    await hass.async_block_till_done()


async def _tick(hass: HomeAssistant, freezer: FrozenDateTimeFactory) -> None:
    freezer.tick(timedelta(seconds=DEFAULT_SCAN_INTERVAL + 1))
    async_fire_time_changed(hass)
    await hass.async_block_till_done()


async def test_extra_entities(
    hass: HomeAssistant, agent: AsyncMock, entry: MockConfigEntry
) -> None:
    await _setup(hass, entry, agent, {"metrics": _metrics()})
    s = hass.states.get
    assert s("sensor.norm_cpu_pressure").state == "1.5"
    assert s("sensor.norm_i_o_pressure").state == "3.0"
    assert s("sensor.norm_oom_kills").state == "2"
    assert s("sensor.norm_processes").state == "470"
    assert s("sensor.norm_blocked_tasks").state == "0"
    assert s("sensor.norm_kubepods_cpu").state == "6.9"
    assert s("sensor.norm_rtx_3050_utilization").state == "7.0"
    assert s("sensor.norm_rtx_3050_power").state == "34.8"
    top = s("sensor.norm_top_cpu_process")
    assert top.state == "4.3"
    assert top.attributes["process"] == "homeassistant (python3.14)"
    assert top.attributes["user"] == "homeassistant"
    assert "via" not in top.attributes
    assert len(top.attributes["processes"]) == 3
    assert "via" not in top.attributes["processes"][0]
    assert top.attributes["processes"][2]["via"] == "ninja"
    assert top.attributes["processes"][2]["count"] == 3
    assert s("binary_sensor.norm_hung_tasks").state == "off"
    assert s("binary_sensor.norm_services").state == "off"
    assert s("binary_sensor.norm_clock_synchronization").state == "off"
    # Disabled by default: full pressure, per-service, swap traffic.
    assert s("sensor.norm_cpu_pressure_full") is None
    assert s("binary_sensor.norm_service_sshd") is None
    assert s("sensor.norm_swap_out") is None
    assert s("sensor.norm_sda_busy") is None
    # PSI works here: no repair.
    assert not ir.async_get(hass).async_get_issue(
        DOMAIN, f"psi_unavailable_{entry.entry_id}"
    )


async def test_intel_gpu_has_only_what_it_reports(
    hass: HomeAssistant,
    agent: AsyncMock,
    entry: MockConfigEntry,
    freezer: FrozenDateTimeFactory,
) -> None:
    """No sensors that could only ever be unknown."""
    state = {"metrics": _metrics(gpus=[INTEL_GPU])}
    await _setup(hass, entry, agent, state)
    s = hass.states.get
    assert s("sensor.norm_intel_gpu_utilization").state == "15.1"
    for missing in ("memory", "temperature", "power"):
        assert s(f"sensor.norm_intel_gpu_{missing}") is None
    # Utilization can be missing for a while; its sensor stays. A GPU that
    # starts to report something gets the sensor for it.
    state["metrics"] = _metrics(gpus=[INTEL_GPU | {"utilization": None, "power": 3.5}])
    await _tick(hass, freezer)
    assert s("sensor.norm_intel_gpu_utilization").state == "unavailable"
    assert s("sensor.norm_intel_gpu_power").state == "3.5"


async def test_hung_task_and_dead_service(
    hass: HomeAssistant,
    agent: AsyncMock,
    entry: MockConfigEntry,
    freezer: FrozenDateTimeFactory,
) -> None:
    state = {"metrics": _metrics()}
    await _setup(hass, entry, agent, state)
    m = _metrics()
    m["processes"]["hung"] = [
        {"pid": 900, "tid": 901, "name": "nvidia-modeset", "seconds": 120.0}
    ]
    m["services"]["services"][1]["state"] = "crashed"
    m["clock"]["synced"] = False
    state["metrics"] = m
    await _tick(hass, freezer)
    hung = hass.states.get("binary_sensor.norm_hung_tasks")
    assert hung.state == "on"
    assert hung.attributes["tasks"][0]["name"] == "nvidia-modeset"
    svc = hass.states.get("binary_sensor.norm_services")
    assert svc.state == "on"
    assert svc.attributes["not_running"] == [{"name": "nginx", "state": "crashed"}]
    assert hass.states.get("binary_sensor.norm_clock_synchronization").state == "on"


async def test_pressure_appears_after_reboot_with_psi(
    hass: HomeAssistant,
    agent: AsyncMock,
    entry: MockConfigEntry,
    freezer: FrozenDateTimeFactory,
) -> None:
    info = copy.deepcopy(INFO) | {"pressure_status": "unavailable"}
    agent.info.side_effect = lambda: copy.deepcopy(info)
    state = {"metrics": _metrics(pressure=None)}
    await _setup(hass, entry, agent, state)
    issues = ir.async_get(hass)
    issue_id = f"psi_unavailable_{entry.entry_id}"
    assert issues.async_get_issue(DOMAIN, issue_id) is not None
    assert hass.states.get("sensor.norm_cpu_pressure") is None

    # Rebooted with psi=1: new boot id, info says ok, pressure arrives.
    info = copy.deepcopy(INFO) | {"pressure_status": "ok", "boot_id": "boot-2"}
    state["metrics"] = _metrics(boot_id="boot-2")
    await _tick(hass, freezer)
    assert issues.async_get_issue(DOMAIN, issue_id) is None
    assert hass.states.get("sensor.norm_cpu_pressure").state == "1.5"


async def test_older_agent_has_none_of_it(
    hass: HomeAssistant, agent: AsyncMock, entry: MockConfigEntry
) -> None:
    await _setup(hass, entry, agent, {"metrics": copy.deepcopy(METRICS)})
    assert hass.states.get("sensor.norm_processes") is None
    assert hass.states.get("binary_sensor.norm_hung_tasks") is None
    assert not ir.async_get(hass).async_get_issue(
        DOMAIN, f"psi_unavailable_{entry.entry_id}"
    )


SMART: dict[str, Any] = {
    "updated": 1_797_896_952.0,
    "age": 60.0,
    "disks": [
        {
            "name": "nvme0n1",
            "model": "Example NVMe 1TB",
            "kind": "nvme",
            "capacity": 1_000_204_886_016,
            "passed": True,
            "temperature": 41.0,
            "power_on_hours": 5806,
            "wear_percent": 3.0,
            "self_test": {
                "kind": "Short",
                "status": "Completed without error",
                "passed": True,
                "hours_ago": 3,
            },
            "status": "ok",
            "reasons": [],
            "checked": 1_797_896_952.0,
            "standby": False,
        },
        {
            "name": "sda",
            "model": "Example HDD 8TB",
            "kind": "hdd",
            "temperature": 38.0,
            "power_on_hours": 44000,
            "status": "ok",
            "reasons": [],
            "checked": 1_797_896_952.0,
            "standby": True,
        },
    ],
}


async def test_disk_health(
    hass: HomeAssistant,
    agent: AsyncMock,
    entry: MockConfigEntry,
    freezer: FrozenDateTimeFactory,
) -> None:
    state = {"metrics": _metrics(smart=copy.deepcopy(SMART))}
    await _setup(hass, entry, agent, state)
    s = hass.states.get
    health = s("sensor.norm_disk_nvme0n1_health")
    assert health.state == "ok"
    assert health.attributes["model"] == "Example NVMe 1TB"
    assert health.attributes["last_self_test"] == "Completed without error"
    assert s("sensor.norm_disk_sda_health").attributes["asleep"] is True
    # Temperatures change often: off by default.
    assert s("sensor.norm_disk_sda_temperature") is None
    assert s("binary_sensor.norm_disk_health").state == "off"

    smart = copy.deepcopy(SMART)
    smart["disks"][1] |= {"status": "fail", "reasons": ["2 pending sectors"]}
    state["metrics"] = _metrics(smart=smart)
    await _tick(hass, freezer)
    assert s("sensor.norm_disk_sda_health").state == "fail"
    problem = s("binary_sensor.norm_disk_health")
    assert problem.state == "on"
    assert problem.attributes["disks"] == [
        {"name": "sda", "status": "fail", "reasons": ["2 pending sectors"]}
    ]


async def test_no_disk_health_without_the_helper(
    hass: HomeAssistant, agent: AsyncMock, entry: MockConfigEntry
) -> None:
    await _setup(hass, entry, agent, {"metrics": _metrics()})
    assert hass.states.get("binary_sensor.norm_disk_health") is None
    assert hass.states.get("sensor.norm_disk_sda_health") is None


UPS: dict[str, Any] = {
    "id": "rack",
    "name": "rack",
    "server": "127.0.0.1:3493",
    "description": None,
    "manufacturer": "Example",
    "model": "Example 1500",
    "status": "online",
    "flags": ["OL"],
    "charging": False,
    "replace_battery": False,
    "overload": False,
    "bypass": False,
    "charge": 100.0,
    "runtime": 1800.0,
    "load": 25.0,
    "power": 250.0,
    "power_nominal": 1000.0,
    "input_voltage": 121.0,
    "output_voltage": 121.0,
    "battery_voltage": 27.0,
    "input_frequency": None,
    "temperature": None,
    "test_result": "Done and passed",
    "alarm": None,
    "problems": [],
}


async def test_ups(
    hass: HomeAssistant,
    agent: AsyncMock,
    entry: MockConfigEntry,
    freezer: FrozenDateTimeFactory,
) -> None:
    state = {"metrics": _metrics(ups=[copy.deepcopy(UPS)])}
    await _setup(hass, entry, agent, state)
    s = hass.states.get
    status = s("sensor.norm_example_1500_status")
    assert status.state == "online"
    assert status.attributes["test_result"] == "Done and passed"
    assert float(s("sensor.norm_example_1500_battery_charge").state) == 100
    assert float(s("sensor.norm_example_1500_runtime").state) == 30
    assert float(s("sensor.norm_example_1500_power").state) == 250
    assert float(s("sensor.norm_example_1500_input_voltage").state) == 121
    # Off by default, and absent readings make no entity at all.
    assert s("sensor.norm_example_1500_battery_voltage") is None
    assert s("sensor.norm_example_1500_input_frequency") is None
    assert s("binary_sensor.norm_example_1500_problem").state == "off"

    ups = copy.deepcopy(UPS) | {
        "status": "on_battery",
        "flags": ["OB", "DISCHRG"],
        "problems": ["on battery"],
        "charge": 87.0,
    }
    state["metrics"] = _metrics(ups=[ups])
    await _tick(hass, freezer)
    assert s("sensor.norm_example_1500_status").state == "on_battery"
    problem = s("binary_sensor.norm_example_1500_problem")
    assert problem.state == "on"
    assert problem.attributes["problems"] == ["on battery"]


async def test_no_ups_entities_without_nut(
    hass: HomeAssistant, agent: AsyncMock, entry: MockConfigEntry
) -> None:
    await _setup(hass, entry, agent, {"metrics": _metrics()})
    assert not [e for e in hass.states.async_entity_ids() if "_problem" in e]


PACKAGES: dict[str, Any] = {
    "manager": "portage",
    "active": True,
    "phase": "Compiling/Merging",
    "started": 1798650000.0,
    "total": 18,
    "done": 13,
    "current": [{"n": 14, "name": "llvm-23.1.3", "phase": "Compiling/Merging"}],
    "remaining": {"count": 4, "seconds": 900.0, "unknown": 1},
    "eta": 4000.0,
    "last": None,
}


async def test_installing_packages(
    hass: HomeAssistant,
    agent: AsyncMock,
    entry: MockConfigEntry,
    freezer: FrozenDateTimeFactory,
) -> None:
    """On while a run is under way, with its progress; gone if unreadable."""
    data = {**copy.deepcopy(METRICS), "packages": copy.deepcopy(PACKAGES)}
    agent.metrics.side_effect = lambda window: copy.deepcopy(data)
    entry.add_to_hass(hass)
    assert await hass.config_entries.async_setup(entry.entry_id)
    await hass.async_block_till_done()

    async def poll() -> Any:
        freezer.tick(timedelta(seconds=DEFAULT_SCAN_INTERVAL))
        async_fire_time_changed(hass)
        await hass.async_block_till_done()
        return hass.states.get("binary_sensor.norm_installing_packages")

    state = hass.states.get("binary_sensor.norm_installing_packages")
    assert state.state == "on"
    assert state.attributes["manager"] == "portage"
    assert (state.attributes["done"], state.attributes["total"]) == (13, 18)
    assert state.attributes["current"] == ["llvm-23.1.3"]

    data["packages"] = {"manager": "portage", "active": False, "current": []}
    assert (await poll()).state == "off"
    data["packages"]["error"] = "add the agent's user to the portage group"
    assert (await poll()).state == "unavailable"


async def test_no_package_sensor_without_a_readable_log(
    hass: HomeAssistant, agent: AsyncMock, entry: MockConfigEntry
) -> None:
    """Older agents, hosts with no package manager and denied logs have none."""
    data = {**METRICS, "packages": {"manager": "portage", "error": "denied"}}
    agent.metrics.side_effect = lambda window: copy.deepcopy(data)
    entry.add_to_hass(hass)
    assert await hass.config_entries.async_setup(entry.entry_id)
    await hass.async_block_till_done()
    assert hass.states.get("binary_sensor.norm_installing_packages") is None
    assert hass.states.get("sensor.norm_cpu_usage").state == "12.5"
