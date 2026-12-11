"""Config flow: paste the pairing string `hostvane pair` prints."""

from __future__ import annotations

from collections.abc import Mapping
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


class HostvaneConfigFlow(ConfigFlow, domain=DOMAIN):
    """Pair with one agent."""

    VERSION = 1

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
                # Pairing an already-known host again refreshes its details.
                self._abort_if_unique_id_configured(updates=data)
                return self.async_create_entry(
                    title=short_name(info.get("hostname", "")) or data[CONF_HOST],
                    data=data,
                )
        return self.async_show_form(
            step_id="user", data_schema=PAIRING_SCHEMA, errors=errors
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
