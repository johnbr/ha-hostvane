"""Polls one agent and follows its event stream."""

from __future__ import annotations

import asyncio
import logging
from datetime import datetime, timedelta
from typing import Any

from homeassistant.config_entries import ConfigEntry
from homeassistant.core import HomeAssistant
from homeassistant.exceptions import ConfigEntryAuthFailed
from homeassistant.helpers import device_registry as dr
from homeassistant.helpers import issue_registry as ir
from homeassistant.helpers.storage import Store
from homeassistant.helpers.update_coordinator import DataUpdateCoordinator, UpdateFailed
from homeassistant.util import dt as dt_util

from .api import HostvaneAuthError, HostvaneClient, HostvaneError, HostvaneNotSupported
from .const import (
    ASLEEP_INTERVAL,
    DOMAIN,
    EVENT_WAIT,
    REBOOT_GRACE,
    STATE_ASLEEP,
    STATE_OFFLINE,
    STATE_ONLINE,
    STATE_REBOOTING,
    STATE_STOPPED,
)
from .history import HistoryBuffer
from .realtime import RealtimeFeed

_LOGGER = logging.getLogger(__name__)

type HostvaneConfigEntry = ConfigEntry[HostvaneCoordinator]

STORE_VERSION = 1
# Retry delays for the event stream: short while asleep, so a wake-up shows
# within seconds; longer for a host that is simply gone.
RETRY_ASLEEP = 10
RETRY_MAX = 30


def short_name(hostname: str) -> str:
    """`norm.example.net` → `norm`, so entity ids stay short."""
    return hostname.split(".", 1)[0] or hostname


def host_store(hass: HomeAssistant, entry_id: str) -> Store[dict[str, Any]]:
    """What survives an HA restart: identity, state, and the last readings
    of a host that is asleep."""
    return Store(hass, STORE_VERSION, f"{DOMAIN}.{entry_id}")


class HostvaneCoordinator(DataUpdateCoordinator[dict[str, Any]]):
    """Fetches /v1/metrics on a timer and /v1/events as a long-poll.

    The host's state is one of online, asleep, rebooting, stopped and
    offline. Only the agent can say a host is going to sleep or shutting
    down; silence it didn't announce is "offline".
    """

    config_entry: HostvaneConfigEntry

    def __init__(
        self,
        hass: HomeAssistant,
        entry: HostvaneConfigEntry,
        client: HostvaneClient,
        info: dict[str, Any],
        interval: int,
        hold_asleep: bool,
        store: Store[dict[str, Any]],
    ) -> None:
        """Start from the info read during setup (or cached)."""
        self.client = client
        self.info = info
        self.host_id: str = info["host_id"]
        self.normal_interval = interval
        self.hold_asleep = hold_asleep
        # Set by setup: the connection details the client was built from.
        self.connection: tuple[Any, ...] = ()
        self.state = STATE_ONLINE
        self.state_since: datetime = dt_util.utcnow()
        self._store = store
        self._instance: str | None = None
        self.history = HistoryBuffer()
        self.realtime = RealtimeFeed(self)
        self._seq = 0
        super().__init__(
            hass,
            _LOGGER,
            config_entry=entry,
            name=f"{DOMAIN} {short_name(info.get('hostname', ''))}",
            update_interval=timedelta(seconds=interval),
        )

    @property
    def window(self) -> int:
        """Average rates over exactly one normal poll interval."""
        return self.normal_interval

    @property
    def supports_history(self) -> bool:
        """Agents before 0.4 keep no fine-step history."""
        return "history" in (self.info.get("capabilities") or [])

    @property
    def supports_events(self) -> bool:
        """Agents before the event stream lack the capability."""
        return "events" in (self.info.get("capabilities") or [])

    # ------------------------------------------------------------ state

    def restore_asleep(self, cached: dict[str, Any]) -> None:
        """HA started while the host sleeps: carry on from the cache."""
        self.state = STATE_ASLEEP
        if since := dt_util.parse_datetime(cached.get("since") or ""):
            self.state_since = since
        self.data = cached["metrics"]
        self.update_interval = timedelta(seconds=ASLEEP_INTERVAL)

    def set_options(self, interval: int, hold_asleep: bool) -> None:
        """New options, applied without a reload."""
        self.normal_interval = interval
        self.hold_asleep = hold_asleep
        if self.state != STATE_ASLEEP:
            self.update_interval = timedelta(seconds=interval)

    def _set_state(self, state: str) -> None:
        if state == self.state:
            return
        _LOGGER.debug("%s: %s -> %s", self.name, self.state, state)
        self.state = state
        self.state_since = dt_util.utcnow()
        self.update_interval = timedelta(
            seconds=ASLEEP_INTERVAL if state == STATE_ASLEEP else self.normal_interval
        )
        self._save()
        # The coordinator only notifies entities when a poll succeeds or
        # first fails; a change between two failed polls (rebooting →
        # offline) or from an event would otherwise never be shown.
        self.async_update_listeners()

    def _save(self, metrics: dict[str, Any] | None = None) -> None:
        asleep = self.state == STATE_ASLEEP
        payload = {
            "info": self.info,
            "state": self.state,
            "since": self.state_since.isoformat(),
            # Only an asleep host's readings are worth showing after a restart.
            "metrics": (metrics or self.data) if asleep else None,
        }
        self.config_entry.async_create_task(
            self.hass, self._store.async_save(payload), f"{self.name} save"
        )

    # ------------------------------------------------------------ polling

    async def _async_update_data(self) -> dict[str, Any]:
        try:
            if self.supports_history:
                data = await self.client.metrics(self.window, self.history.last_t)
                # The card's, never an entity's or the cache's.
                self.history.extend(data.pop("history", None) or {})
            else:
                data = await self.client.metrics(self.window)
            if data.get("boot_id") != self.info.get("boot_id"):
                await self._refresh_info()
        except HostvaneAuthError as err:
            raise ConfigEntryAuthFailed(str(err)) from err
        except HostvaneError as err:
            return self._unreachable(str(err))
        if data.get("host_id") != self.host_id:
            # Another machine now answers at this address.
            self._set_state(STATE_OFFLINE)
            raise UpdateFailed(
                f"a different host ({data.get('host_id')}) answers here; "
                "reconfigure the entry if it moved"
            )
        if (data.get("suspend") or {}).get("pending"):
            # Announced, but other sleep hooks are still running. These are
            # the readings to show while it sleeps, so cache them.
            if self.state == STATE_ASLEEP:
                self._save(data)
            else:
                self._set_state(STATE_ASLEEP)
        else:
            self._set_state(STATE_ONLINE)
        return data

    def _unreachable(self, err: str) -> dict[str, Any]:
        if self.state == STATE_ASLEEP:
            if self.hold_asleep and self.data is not None:
                return self.data
            raise UpdateFailed(f"asleep ({err})")
        if self.state == STATE_REBOOTING:
            if dt_util.utcnow() - self.state_since > timedelta(seconds=REBOOT_GRACE):
                self._set_state(STATE_OFFLINE)
        elif self.state == STATE_ONLINE:
            self._set_state(STATE_OFFLINE)
        raise UpdateFailed(err)

    async def _refresh_info(self) -> None:
        """The host rebooted: the kernel (and maybe hardware) may have changed."""
        self.info = await self.client.info()
        dr.async_get(self.hass).async_get_or_create(
            config_entry_id=self.config_entry.entry_id,
            identifiers={(DOMAIN, self.host_id)},
            sw_version=self.info.get("kernel"),
        )
        self.update_issues()
        self._save()

    @property
    def psi_issue_id(self) -> str:
        """Repair issue for a host without pressure data."""
        return f"psi_unavailable_{self.config_entry.entry_id}"

    def update_issues(self) -> None:
        """Raise or clear repairs that follow from the agent's info.

        Pressure (PSI) needs a kernel boot option on some distributions, so
        it is worth telling the user once; a reboot with it set clears it.
        """
        status = self.info.get("pressure_status")
        if status in (None, "ok"):
            # None: an agent from before pressure was collected.
            ir.async_delete_issue(self.hass, DOMAIN, self.psi_issue_id)
            return
        ir.async_create_issue(
            self.hass,
            DOMAIN,
            self.psi_issue_id,
            is_fixable=False,
            is_persistent=False,
            severity=ir.IssueSeverity.WARNING,
            translation_key="psi_unavailable",
            translation_placeholders={
                "host": short_name(self.info.get("hostname", "")),
                "kernel": str(self.info.get("kernel", "")),
            },
            learn_more_url="https://github.com/johnbr/ha-hostvane#pressure-stall-information",
        )

    # ------------------------------------------------------------ events

    async def async_listen_events(self) -> None:
        """Follow /v1/events until the entry unloads (the task is cancelled)."""
        delay = RETRY_ASLEEP
        while True:
            try:
                batch = await self.client.events(self._instance, self._seq, EVENT_WAIT)
            except HostvaneNotSupported:
                _LOGGER.debug("%s: agent has no event stream", self.name)
                return
            except HostvaneError as err:
                # Asleep, rebooting, gone, or the token was changed (the poll
                # raises reauth for that). Polls report it; stay quiet here.
                _LOGGER.debug("%s: event stream: %s", self.name, err)
                await asyncio.sleep(delay)
                if self.state == STATE_ASLEEP:
                    delay = RETRY_ASLEEP
                else:
                    delay = min(delay * 2, RETRY_MAX)
                continue
            delay = RETRY_ASLEEP
            await self.handle_batch(batch)

    async def handle_batch(self, batch: dict[str, Any]) -> None:
        """Act on one answer from /v1/events."""
        instance = batch.get("instance")
        seq = int(batch.get("seq") or 0)
        suspending = bool(batch.get("suspending"))
        if batch.get("reset") or instance != self._instance:
            # First contact, or the agent restarted: what it reports from
            # before we were listening is history, not news.
            self._instance, self._seq = instance, seq
            if suspending:
                self._set_state(STATE_ASLEEP)
            elif self.state != STATE_ONLINE:
                await self.async_request_refresh()
            return
        last: str | None = None
        for event in batch.get("events") or []:
            kind = event.get("event")
            if kind == "suspend":
                self._set_state(STATE_ASLEEP)
            elif kind == "stopping":
                reboot = event.get("reason") == "reboot"
                # The host said it is going: its readings end here, and the
                # failed polls that follow are expected, not an error (the
                # coordinator logs one only when the last poll succeeded).
                self.last_update_success = False
                self._set_state(STATE_REBOOTING if reboot else STATE_STOPPED)
            elif kind == "resume":
                _LOGGER.debug("%s: woke after %s s", self.name, event.get("slept"))
            last = kind
        self._seq = max(self._seq, seq)
        # The agent answered, so the host is up, unless its newest news is
        # that it is going away.
        going = last in ("suspend", "stopping") or suspending
        # A UPS going onto battery (or back) can't wait for the next poll, nor
        # can the next package of an update somebody is watching.
        if not going and (
            self.state != STATE_ONLINE or last in ("resume", "ups", "packages")
        ):
            await self.async_request_refresh()
