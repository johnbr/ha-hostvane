"""The agent's fine-step readings, kept in memory for the card.

Each poll brings the 10-s points since the last one; they are never written
to the recorder (which already has one row per poll). After an HA restart the
first poll asks for everything the agent still holds, a day at most.
"""

from __future__ import annotations

from bisect import bisect_right
from typing import Any

KEEP = 86_400.0
SERIES = ("cpu", "iowait", "memory")


class HistoryBuffer:
    """Columns of points: `t[i]` goes with `cpu[i]`, `memory[i]`, ..."""

    def __init__(self) -> None:
        """Start empty."""
        self.step: float | None = None
        self.t: list[float] = []
        self.cols: dict[str, list[float | None]] = {k: [] for k in SERIES}
        self.net: dict[str, tuple[list[float | None], list[float | None]]] = {}

    @property
    def last_t(self) -> float:
        """Time of the newest point, 0 when empty (ask for everything)."""
        return self.t[-1] if self.t else 0.0

    def extend(self, series: dict[str, Any]) -> None:
        """Append the points an agent sent; older or repeated ones are skipped."""
        ts = series.get("t") or []
        if not ts:
            return
        self.step = series.get("step") or self.step
        first = bisect_right(ts, self.last_t)
        if first >= len(ts):
            return
        n = len(self.t)
        add = len(ts) - first
        self.t.extend(ts[first:])
        for key in SERIES:
            vals = series.get(key) or []
            self.cols[key].extend(_pad(vals[first:], add))
        seen = set()
        for nic in series.get("network") or []:
            name = nic.get("name")
            if not name:
                continue
            seen.add(name)
            rx, tx = self.net.setdefault(name, ([None] * n, [None] * n))
            rx.extend(_pad((nic.get("rx") or [])[first:], add))
            tx.extend(_pad((nic.get("tx") or [])[first:], add))
        for name, (rx, tx) in self.net.items():
            if name not in seen:
                rx.extend([None] * add)
                tx.extend([None] * add)
        self._trim()

    def _trim(self) -> None:
        cut = bisect_right(self.t, self.t[-1] - KEEP)
        if not cut:
            return
        del self.t[:cut]
        for col in self.cols.values():
            del col[:cut]
        for name in list(self.net):
            rx, tx = self.net[name]
            del rx[:cut], tx[:cut]
            if not any(v is not None for v in rx + tx):
                del self.net[name]

    def since(self, since: float) -> dict[str, Any] | None:
        """The points newer than `since`, as the card takes them."""
        i = bisect_right(self.t, since)
        if i >= len(self.t):
            return None
        return {
            "step": self.step,
            "t": self.t[i:],
            **{k: v[i:] for k, v in self.cols.items()},
            "network": {
                name: {"rx": rx[i:], "tx": tx[i:]}
                for name, (rx, tx) in self.net.items()
            },
        }


def _pad(vals: list[Any], n: int) -> list[Any]:
    vals = list(vals[:n])
    return vals + [None] * (n - len(vals))
