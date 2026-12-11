"""Config, reauth, reconfigure and options flows."""

from __future__ import annotations

from collections.abc import Generator
from ipaddress import ip_address
from unittest.mock import AsyncMock, MagicMock, patch

import pytest
from pytest_homeassistant_custom_component.common import MockConfigEntry

from homeassistant import config_entries
from homeassistant.core import HomeAssistant
from homeassistant.data_entry_flow import FlowResultType
from homeassistant.helpers.service_info.zeroconf import ZeroconfServiceInfo

from custom_components.hostvane.api import HostvaneAuthError, HostvaneConnectionError
from custom_components.hostvane.const import CONF_FINGERPRINT, CONF_TOKEN, DOMAIN

from .conftest import FP, HOST_ID, INFO, PAIRING, TOKEN


@pytest.fixture
def report() -> Generator[MagicMock]:
    """HA's report of a flow reloading an entry behind its update listener.

    The test harness's HA unloads the entry before its check runs, so this
    does not catch the old behaviour; the live log is the real test."""
    with patch("homeassistant.config_entries.report_usage") as mock:
        yield mock


async def test_user_flow(hass: HomeAssistant, agent: AsyncMock) -> None:
    result = await hass.config_entries.flow.async_init(
        DOMAIN, context={"source": config_entries.SOURCE_USER}
    )
    assert result["type"] is FlowResultType.FORM
    result = await hass.config_entries.flow.async_configure(
        result["flow_id"], {"pairing": PAIRING}
    )
    assert result["type"] is FlowResultType.CREATE_ENTRY
    assert result["title"] == "norm"
    assert result["result"].unique_id == HOST_ID
    assert result["data"] == {
        "host": "172.31.0.3",
        "port": 9640,
        CONF_TOKEN: TOKEN,
        CONF_FINGERPRINT: FP,
    }


@pytest.mark.parametrize(
    ("side_effect", "error"),
    [
        (HostvaneAuthError("x"), "invalid_auth"),
        (HostvaneConnectionError("x"), "cannot_connect"),
    ],
)
async def test_user_flow_errors(
    hass: HomeAssistant, agent: AsyncMock, side_effect: Exception, error: str
) -> None:
    agent.info.side_effect = side_effect
    result = await hass.config_entries.flow.async_init(
        DOMAIN, context={"source": config_entries.SOURCE_USER}
    )
    result = await hass.config_entries.flow.async_configure(
        result["flow_id"], {"pairing": PAIRING}
    )
    assert result["type"] is FlowResultType.FORM
    assert result["errors"] == {"base": error}

    # Recovers once the agent answers.
    agent.info.side_effect = lambda: dict(INFO)
    result = await hass.config_entries.flow.async_configure(
        result["flow_id"], {"pairing": PAIRING}
    )
    assert result["type"] is FlowResultType.CREATE_ENTRY


async def test_user_flow_bad_string(hass: HomeAssistant, agent: AsyncMock) -> None:
    result = await hass.config_entries.flow.async_init(
        DOMAIN, context={"source": config_entries.SOURCE_USER}
    )
    result = await hass.config_entries.flow.async_configure(
        result["flow_id"], {"pairing": "nope"}
    )
    assert result["errors"] == {"base": "not_pairing_string"}
    agent.info.assert_not_called()


async def test_user_flow_already_configured_updates(
    hass: HomeAssistant, agent: AsyncMock, entry: MockConfigEntry
) -> None:
    entry.add_to_hass(hass)
    moved = PAIRING.replace("172.31.0.3", "172.31.0.9")
    result = await hass.config_entries.flow.async_init(
        DOMAIN, context={"source": config_entries.SOURCE_USER}
    )
    result = await hass.config_entries.flow.async_configure(
        result["flow_id"], {"pairing": moved}
    )
    assert result["type"] is FlowResultType.ABORT
    assert result["reason"] == "already_configured"
    assert entry.data["host"] == "172.31.0.9"


async def test_reauth(
    hass: HomeAssistant, agent: AsyncMock, entry: MockConfigEntry
) -> None:
    entry.add_to_hass(hass)
    result = await entry.start_reauth_flow(hass)
    assert result["step_id"] == "reauth_confirm"
    new_token = "cd" * 32
    result = await hass.config_entries.flow.async_configure(
        result["flow_id"], {"pairing": PAIRING.replace(TOKEN, new_token)}
    )
    assert result["type"] is FlowResultType.ABORT
    assert result["reason"] == "reauth_successful"
    assert entry.data[CONF_TOKEN] == new_token
    await hass.async_block_till_done()
    await hass.config_entries.async_unload(entry.entry_id)


async def test_reauth_wrong_host(
    hass: HomeAssistant, agent: AsyncMock, entry: MockConfigEntry
) -> None:
    entry.add_to_hass(hass)
    agent.info.side_effect = lambda: {**INFO, "host_id": "ffffffffffffffffffffffff"}
    result = await entry.start_reauth_flow(hass)
    result = await hass.config_entries.flow.async_configure(
        result["flow_id"], {"pairing": PAIRING}
    )
    assert result["type"] is FlowResultType.ABORT
    assert result["reason"] == "wrong_host"


async def test_reconfigure(
    hass: HomeAssistant, agent: AsyncMock, entry: MockConfigEntry
) -> None:
    entry.add_to_hass(hass)
    result = await entry.start_reconfigure_flow(hass)
    result = await hass.config_entries.flow.async_configure(
        result["flow_id"], {"pairing": PAIRING.replace(":9640", ":9641")}
    )
    assert result["reason"] == "reconfigure_successful"
    assert entry.data["port"] == 9641
    await hass.async_block_till_done()
    await hass.config_entries.async_unload(entry.entry_id)


async def test_reconfigure_loaded(
    hass: HomeAssistant,
    agent: AsyncMock,
    entry: MockConfigEntry,
    report: MagicMock,
) -> None:
    """A running entry reloads through its own listener, without HA's warning."""
    entry.add_to_hass(hass)
    assert await hass.config_entries.async_setup(entry.entry_id)
    await hass.async_block_till_done()
    first = entry.runtime_data
    result = await entry.start_reconfigure_flow(hass)
    result = await hass.config_entries.flow.async_configure(
        result["flow_id"], {"pairing": PAIRING.replace(":9640", ":9641")}
    )
    assert result["reason"] == "reconfigure_successful"
    await hass.async_block_till_done()
    assert entry.runtime_data is not first
    assert entry.runtime_data.connection[1] == 9641
    assert not report.called


async def test_options(
    hass: HomeAssistant, agent: AsyncMock, entry: MockConfigEntry
) -> None:
    entry.add_to_hass(hass)
    assert await hass.config_entries.async_setup(entry.entry_id)
    await hass.async_block_till_done()
    result = await hass.config_entries.options.async_init(entry.entry_id)
    result = await hass.config_entries.options.async_configure(
        result["flow_id"], {"scan_interval": 60, "hold_while_asleep": False}
    )
    assert result["type"] is FlowResultType.CREATE_ENTRY
    await hass.async_block_till_done()
    assert entry.runtime_data.window == 60
    assert entry.runtime_data.hold_asleep is False
    agent.metrics.assert_called_with(60)


def _zc(host_id: str | None, address: str = "172.31.0.9") -> ZeroconfServiceInfo:
    props = {"api": "1"} | ({"id": host_id} if host_id else {})
    return ZeroconfServiceInfo(
        ip_address=ip_address(address),
        ip_addresses=[ip_address("fe80::1"), ip_address(address)],
        hostname="norm.local.",
        name="norm._hostvane._tcp.local.",
        port=9640,
        type="_hostvane._tcp.local.",
        properties=props,
    )


async def test_zeroconf_new_host(hass: HomeAssistant, agent: AsyncMock) -> None:
    result = await hass.config_entries.flow.async_init(
        DOMAIN, context={"source": config_entries.SOURCE_ZEROCONF}, data=_zc(HOST_ID)
    )
    assert result["type"] is FlowResultType.FORM
    assert result["step_id"] == "zeroconf_confirm"
    result = await hass.config_entries.flow.async_configure(
        result["flow_id"], {"pairing": PAIRING}
    )
    assert result["type"] is FlowResultType.CREATE_ENTRY
    assert result["result"].unique_id == HOST_ID


async def test_zeroconf_pairing_for_another_host(
    hass: HomeAssistant, agent: AsyncMock
) -> None:
    result = await hass.config_entries.flow.async_init(
        DOMAIN, context={"source": config_entries.SOURCE_ZEROCONF}, data=_zc("f" * 24)
    )
    result = await hass.config_entries.flow.async_configure(
        result["flow_id"], {"pairing": PAIRING}
    )
    assert result["type"] is FlowResultType.FORM
    assert result["errors"] == {"base": "wrong_host"}


async def test_zeroconf_follows_a_moved_host(
    hass: HomeAssistant, agent: AsyncMock, entry: MockConfigEntry
) -> None:
    entry.add_to_hass(hass)
    result = await hass.config_entries.flow.async_init(
        DOMAIN, context={"source": config_entries.SOURCE_ZEROCONF}, data=_zc(HOST_ID)
    )
    assert result["type"] is FlowResultType.ABORT
    assert result["reason"] == "already_configured"
    assert entry.data["host"] == "172.31.0.9"


async def test_zeroconf_reloads_a_loaded_host_that_moved(
    hass: HomeAssistant,
    agent: AsyncMock,
    entry: MockConfigEntry,
    caplog: pytest.LogCaptureFixture,
    report: MagicMock,
) -> None:
    """A real move reloads through the entry's own listener; a repeat of the
    same announcement changes nothing."""
    entry.add_to_hass(hass)
    assert await hass.config_entries.async_setup(entry.entry_id)
    await hass.async_block_till_done()
    first = entry.runtime_data

    await hass.config_entries.flow.async_init(
        DOMAIN, context={"source": config_entries.SOURCE_ZEROCONF}, data=_zc(HOST_ID)
    )
    await hass.async_block_till_done()
    assert entry.data["host"] == "172.31.0.9"
    moved = entry.runtime_data
    assert moved is not first
    assert moved.connection[0] == "172.31.0.9"
    assert "moved: 172.31.0.3:9640 -> 172.31.0.9:9640" in caplog.text

    await hass.config_entries.flow.async_init(
        DOMAIN, context={"source": config_entries.SOURCE_ZEROCONF}, data=_zc(HOST_ID)
    )
    await hass.async_block_till_done()
    assert entry.runtime_data is moved
    assert not report.called


async def test_zeroconf_ignores_an_ipv6_only_discovery(
    hass: HomeAssistant, agent: AsyncMock, entry: MockConfigEntry
) -> None:
    """Avahi can resolve the AAAA record alone: that is not a move."""
    entry.add_to_hass(hass)
    before = entry.data["host"]
    info = _zc(HOST_ID)
    info = ZeroconfServiceInfo(
        ip_address=ip_address("fd4a::5"),
        ip_addresses=[ip_address("fd4a::5")],
        hostname=info.hostname,
        name=info.name,
        port=info.port,
        type=info.type,
        properties=info.properties,
    )
    result = await hass.config_entries.flow.async_init(
        DOMAIN, context={"source": config_entries.SOURCE_ZEROCONF}, data=info
    )
    assert result["type"] is FlowResultType.ABORT
    assert result["reason"] == "already_configured"
    assert entry.data["host"] == before


async def test_zeroconf_keeps_a_loopback_pairing(
    hass: HomeAssistant, agent: AsyncMock
) -> None:
    entry = MockConfigEntry(
        domain=DOMAIN,
        unique_id=HOST_ID,
        data={
            "host": "127.0.0.1",
            "port": 9640,
            CONF_TOKEN: TOKEN,
            CONF_FINGERPRINT: FP,
        },
    )
    entry.add_to_hass(hass)
    result = await hass.config_entries.flow.async_init(
        DOMAIN, context={"source": config_entries.SOURCE_ZEROCONF}, data=_zc(HOST_ID)
    )
    assert result["type"] is FlowResultType.ABORT
    assert entry.data["host"] == "127.0.0.1"


async def test_zeroconf_without_id(hass: HomeAssistant, agent: AsyncMock) -> None:
    result = await hass.config_entries.flow.async_init(
        DOMAIN, context={"source": config_entries.SOURCE_ZEROCONF}, data=_zc(None)
    )
    assert result["type"] is FlowResultType.ABORT
    assert result["reason"] == "not_hostvane"
