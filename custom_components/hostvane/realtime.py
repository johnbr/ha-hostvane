"""Live readings for the card, a second apart, while somebody watches.

This is apart from the coordinator on purpose. Every entity follows the
coordinator, so polling it each second would write a row per entity per
second to the recorder. What arrives here goes to the cards that asked for it
and nowhere else: no entity, no history buffer, no cache.
"""

from __future__ import annotations

import asyncio
import logging
from collections.abc import Callable
from typing import TYPE_CHECKING, Any

from homeassistant.core import CALLBACK_TYPE, callback

from .api import HostvaneError
from .const import STATE_ONLINE

if TYPE_CHECKING:
    from .coordinator import HostvaneCoordinator

_LOGGER = logging.getLogger(__name__)

# Seconds between readings: the agent's own pace when it can go live, else
# how often an older one samples (its default).
LIVE_STEP = 1
FALLBACK_STEP = 5
# Never ask more often than this, whatever the agent answers.
MIN_GAP = 0.5
# Wait after an error, or while the host is down; the coordinator is what
# finds out, and says, how the host is.
RETRY = 5

# What a live answer renews, all read from /proc and /sys/fs/cgroup on every
# sample. The rest of the payload is only as new as its own slower collector,
# and comes with the coordinator's polls.
LIVE_KEYS = (
    "time",
    "cpu",
    "load",
    "memory",
    "network",
    "disks",
    "pressure",
    "vm",
    "cgroups",
)


def _live_metrics(data: dict[str, Any]) -> dict[str, Any]:
    """The live part of an answer. GPUs belong to it only when the agent read
    them for this: before 0.13 they came at their own pace, once a minute."""
    out = {k: data[k] for k in LIVE_KEYS if k in data}
    if (data.get("collectors") or {}).get("gpu_live"):
        out["gpus"] = data.get("gpus") or []
    return out


type LiveListener = Callable[[dict[str, Any] | None], None]


class RealtimeFeed:
    """One live loop per host, however many cards watch it.

    It runs from the first subscriber to the last. The agent goes back to its
    normal pace by itself a few seconds after the requests stop.
    """

    def __init__(self, coordinator: HostvaneCoordinator) -> None:
        """Start idle."""
        self._coordinator = coordinator
        self._listeners: dict[object, LiveListener] = {}
        self._task: asyncio.Task[None] | None = None

    @property
    def running(self) -> bool:
        """Whether anybody is watching."""
        return self._task is not None

    @callback
    def async_subscribe(self, listener: LiveListener) -> CALLBACK_TYPE:
        """Call `listener` with each reading, and with None if the feed ends."""
        key = object()
        self._listeners[key] = listener
        if self._task is None:
            coordinator = self._coordinator
            self._task = coordinator.config_entry.async_create_background_task(
                coordinator.hass, self._run(), f"{coordinator.name} realtime"
            )

        @callback
        def unsubscribe() -> None:
            self._listeners.pop(key, None)
            if not self._listeners:
                self._cancel()

        return unsubscribe

    @callback
    def async_stop(self) -> None:
        """The entry unloads: tell whoever still watches."""
        self._cancel()
        listeners, self._listeners = self._listeners, {}
        for listener in listeners.values():
            listener(None)

    @callback
    def _cancel(self) -> None:
        if self._task is not None:
            self._task.cancel()
            self._task = None

    async def _run(self) -> None:
        coordinator = self._coordinator
        loop = asyncio.get_running_loop()
        while True:
            if coordinator.state != STATE_ONLINE:
                await asyncio.sleep(RETRY)
                continue
            start = loop.time()
            try:
                data = await coordinator.client.live(FALLBACK_STEP)
            except HostvaneError as err:
                _LOGGER.debug("%s: realtime: %s", coordinator.name, err)
                await asyncio.sleep(RETRY)
                continue
            if data.get("host_id") != coordinator.host_id:
                # Another machine answers here; the next poll reports it.
                await asyncio.sleep(RETRY)
                continue
            # A live answer comes with the agent's next sample, which paces
            # this loop. An older agent ignores the request to go live and
            # answers at once, so it is asked at the pace it samples.
            live = bool(data.get("live"))
            step = LIVE_STEP if live else FALLBACK_STEP
            reading = {
                "interval": step,
                "metrics": _live_metrics(data),
            }
            for listener in list(self._listeners.values()):
                listener(reading)
            gap = MIN_GAP if live else step
            await asyncio.sleep(max(0.0, gap - (loop.time() - start)))
