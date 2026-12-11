"""Config flow: paste the pairing string `hostvane pair` prints."""

from __future__ import annotations

import logging
from collections.abc import Mapping
from ipaddress import ip_address
from typing import Any

import probatio

from homeassistant.config_entries import (
    ConfigEntry,
    ConfigFlow,
    ConfigFlowResult,
    OptionsFlow,
)
from homeassistant.const import CONF_HOST, CONF_PORT
from homeassistant.core import callback
from homeassistant.helpers.aiohttp_client import async_get_clientsession
from homeassistant.helpers.selector import (
    BooleanSelector,
    NumberSelector,
    NumberSelectorConfig,
    NumberSelectorMode,
    TextSelector,
    TextSelectorConfig,
    TextSelectorType,
)
from homeassistant.helpers.service_info.zeroconf import ZeroconfServiceInfo

from .api import HostvaneAuthError, HostvaneClient, HostvaneError
from .const import (
    CONF_FINGERPRINT,
    CONF_HOLD_ASLEEP,
    CONF_SCAN_INTERVAL,
    CONF_TOKEN,
    DEFAULT_HOLD_ASLEEP,
    DEFAULT_SCAN_INTERVAL,
    DOMAIN,
    MAX_SCAN_INTERVAL,
    MIN_SCAN_INTERVAL,
)
from .coordinator import short_name
from .pairing import PairingError, parse

CONF_PAIRING = "pairing"

PAIRING_SCHEMA = probatio.Schema(
    {
        probatio.Required(CONF_PAIRING): TextSelector(
            TextSelectorConfig(type=TextSelectorType.PASSWORD)
        ),
    }
)

_LOGGER = logging.getLogger(__name__)


class HostvaneConfigFlow(ConfigFlow, domain=DOMAIN):
    """Pair with one agent."""

    VERSION = 1

    _discovered_name: str | None = None

    @staticmethod
    @callback
    def async_get_options_flow(config_entry: ConfigEntry) -> HostvaneOptionsFlow:
        """Options: the poll interval."""
        return HostvaneOptionsFlow()

    async def _validate(
        self, pairing_text: str
    ) -> tuple[dict[str, Any] | None, dict[str, Any] | None, dict[str, str]]:
        """Return (entry data, agent info, errors)."""
        try:
            p = parse(pairing_text)
        except PairingError as err:
            return None, None, {"base": str(err)}
        client = HostvaneClient(
            async_get_clientsession(self.hass), p.host, p.port, p.token, p.fingerprint
        )
        try:
            info = await client.info()
        except HostvaneAuthError:
            return None, None, {"base": "invalid_auth"}
        except HostvaneError:
            return None, None, {"base": "cannot_connect"}
        if not isinstance(info.get("host_id"), str) or not info.get("api"):
            return None, None, {"base": "cannot_connect"}
        data = {
            CONF_HOST: p.host,
            CONF_PORT: p.port,
            CONF_TOKEN: p.token,
            CONF_FINGERPRINT: p.fingerprint,
        }
        return data, info, {}

    async def async_step_user(
        self, user_input: dict[str, Any] | None = None
    ) -> ConfigFlowResult:
        """Ask for the pairing string."""
        errors: dict[str, str] = {}
        if user_input is not None:
            data, info, errors = await self._validate(user_input[CONF_PAIRING])
            if data and info:
                await self.async_set_unique_id(info["host_id"])
                # Pairing an already-known host again refreshes its details;
                # the entry's update listener reloads it if they changed.
                self._abort_if_unique_id_configured(
                    updates=data, reload_on_update=False
                )
                return self.async_create_entry(
                    title=short_name(info.get("hostname", "")) or data[CONF_HOST],
                    data=data,
                )
        return self.async_show_form(
            step_id="user", data_schema=PAIRING_SCHEMA, errors=errors
        )

    async def async_step_zeroconf(
        self, discovery_info: ZeroconfServiceInfo
    ) -> ConfigFlowResult:
        """An agent announced itself over mDNS (`_hostvane._tcp`)."""
        host_id = discovery_info.properties.get("id")
        if not host_id:
            return self.async_abort(reason="not_hostvane")
        await self.async_set_unique_id(host_id)
        ipv4 = next((a for a in discovery_info.ip_addresses if a.version == 4), None)
        # A paired host that moved: follow it, unless it was paired over
        # loopback (HA on the same machine), which outlives any address.
        for entry in self._async_current_entries(include_ignore=False):
            if entry.unique_id == host_id and _is_loopback(entry.data.get(CONF_HOST)):
                return self.async_abort(reason="already_configured")
        entry = self.hass.config_entries.async_entry_for_domain_unique_id(
            DOMAIN, host_id
        )
        if (
            ipv4 is not None
            and entry is not None
            and (entry.data.get(CONF_HOST), entry.data.get(CONF_PORT))
            != (str(ipv4), discovery_info.port)
        ):
            _LOGGER.warning(
                "%s moved: %s:%s -> %s:%s (addresses announced: %s)",
                entry.title,
                entry.data.get(CONF_HOST),
                entry.data.get(CONF_PORT),
                ipv4,
                discovery_info.port,
                ", ".join(str(a) for a in discovery_info.ip_addresses),
            )
        if ipv4 is None:
            # Avahi resolves a host's IPv4 and IPv6 records separately, so one
            # discovery can carry only an IPv6 address. Following it would swap
            # a working entry onto another address family and back again, a
            # reload each time; only an IPv4 address is followed.
            self._abort_if_unique_id_configured()
        else:
            self._abort_if_unique_id_configured(
                updates={CONF_HOST: str(ipv4), CONF_PORT: discovery_info.port},
                reload_on_update=False,
            )
        self._discovered_name = short_name(
            discovery_info.hostname.removesuffix(".local.")
        )
        self.context["title_placeholders"] = {"name": self._discovered_name}
        return await self.async_step_zeroconf_confirm()

    async def async_step_zeroconf_confirm(
        self, user_input: dict[str, Any] | None = None
    ) -> ConfigFlowResult:
        """Discovered: the pairing string is still needed for the token."""
        errors: dict[str, str] = {}
        if user_input is not None:
            data, info, errors = await self._validate(user_input[CONF_PAIRING])
            if data and info:
                if info["host_id"] != self.unique_id:
                    errors = {"base": "wrong_host"}
                else:
                    return self.async_create_entry(
                        title=short_name(info.get("hostname", "")) or data[CONF_HOST],
                        data=data,
                    )
        return self.async_show_form(
            step_id="zeroconf_confirm",
            data_schema=PAIRING_SCHEMA,
            errors=errors,
            description_placeholders={"name": self._discovered_name or ""},
        )

    async def async_step_reauth(
        self, entry_data: Mapping[str, Any]
    ) -> ConfigFlowResult:
        """The token or certificate no longer matches."""
        return await self.async_step_reauth_confirm()

    async def async_step_reauth_confirm(
        self, user_input: dict[str, Any] | None = None
    ) -> ConfigFlowResult:
        """Ask for a fresh pairing string."""
        return await self._repair_step(
            "reauth_confirm", self._get_reauth_entry(), user_input
        )

    async def async_step_reconfigure(
        self, user_input: dict[str, Any] | None = None
    ) -> ConfigFlowResult:
        """The host moved to another address or port."""
        return await self._repair_step(
            "reconfigure", self._get_reconfigure_entry(), user_input
        )

    async def _repair_step(
        self, step_id: str, entry: ConfigEntry, user_input: dict[str, Any] | None
    ) -> ConfigFlowResult:
        errors: dict[str, str] = {}
        if user_input is not None:
            data, info, errors = await self._validate(user_input[CONF_PAIRING])
            if data and info:
                await self.async_set_unique_id(info["host_id"])
                self._abort_if_unique_id_mismatch(reason="wrong_host")
                if entry.update_listeners:
                    # Loaded: its update listener reloads for new connection
                    # details (HA warns if a flow reloads behind a listener).
                    self.hass.config_entries.async_update_entry(
                        entry, data={**entry.data, **data}
                    )
                    return self.async_abort(reason=f"{step_id}_successful")
                return self.async_update_reload_and_abort(entry, data_updates=data)
        return self.async_show_form(
            step_id=step_id,
            data_schema=PAIRING_SCHEMA,
            errors=errors,
            description_placeholders={"name": entry.title},
        )


class HostvaneOptionsFlow(OptionsFlow):
    """Poll interval, and whether a sleeping host keeps its readings."""

    async def async_step_init(
        self, user_input: dict[str, Any] | None = None
    ) -> ConfigFlowResult:
        """Show and save the options."""
        if user_input is not None:
            return self.async_create_entry(
                data={
                    CONF_SCAN_INTERVAL: int(user_input[CONF_SCAN_INTERVAL]),
                    CONF_HOLD_ASLEEP: bool(user_input[CONF_HOLD_ASLEEP]),
                }
            )
        options = self.config_entry.options
        interval = options.get(CONF_SCAN_INTERVAL, DEFAULT_SCAN_INTERVAL)
        hold = options.get(CONF_HOLD_ASLEEP, DEFAULT_HOLD_ASLEEP)
        schema = probatio.Schema(
            {
                probatio.Required(CONF_SCAN_INTERVAL, default=interval): NumberSelector(
                    NumberSelectorConfig(
                        min=MIN_SCAN_INTERVAL,
                        max=MAX_SCAN_INTERVAL,
                        step=1,
                        unit_of_measurement="s",
                        mode=NumberSelectorMode.BOX,
                    )
                ),
                probatio.Required(CONF_HOLD_ASLEEP, default=hold): BooleanSelector(),
            }
        )
        return self.async_show_form(step_id="init", data_schema=schema)


def _is_loopback(host: Any) -> bool:
    if host == "localhost":
        return True
    try:
        return ip_address(str(host).strip("[]")).is_loopback
    except ValueError:
        return False
