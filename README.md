# hostvane

A tiny Linux host-metrics agent and a Home Assistant integration to read it.

The agent is one Rust binary that uses about 5 MB of RAM and almost no CPU. It reads `/proc` and `/sys` directly and serves a small JSON API over TLS 1.3. That TLS includes the X25519MLKEM768 post-quantum hybrid. Home Assistant polls the API, pinning the agent's certificate and authenticating with a token.

> **Status:** early development. The agent API is at v1. The integration covers the readings below and tells a sleeping host from a dead one; the extras are in progress.

## What it reports

- CPU usage, user, system, iowait and steal, averaged over the exact window the caller asks for. Iowait is not counted as busy.
- Load averages.
- Memory and swap.
- Usage of each real filesystem. Bind mounts are reported once; container, kubelet and pseudo filesystems are skipped.
- Throughput, errors and drops for each physical network interface. Per-container `veth`, `lxc` and `cilium` interfaces are skipped, so they don't pile up entities.
- Every hwmon temperature, with the CPU package reading marked.
- Boot time and uptime.
- Suspend and resume, start and shutdown, pushed to Home Assistant as they happen. A machine that sleeps is told apart from one that died, and no rate is ever averaged across a sleep.

Planned: top processes and hung-task (D-state) detection, pressure stall information, swap and OOM activity, disk I/O, NVIDIA/AMD GPUs, service and cgroup status, clock sync, and a Prometheus endpoint.

## Install the agent

From a release archive:

```sh
tar xf hostvane-*-x86_64-linux-gnu.tar.gz && cd hostvane-*/
sudo ./install.sh
```

From source (Rust 1.85 or later):

```sh
cargo build --release --manifest-path agent/Cargo.toml
sudo ./install.sh agent/target/release/hostvane
```

`install.sh` does the following:

- creates a `hostvane` system user;
- installs the binary to `/usr/local/bin`;
- writes `/etc/hostvane/hostvane.toml` (only if it doesn't exist yet);
- adds and starts a systemd or OpenRC service;
- installs a sleep hook for elogind or systemd, so a suspend shows in Home Assistant as `asleep`;
- prints the pairing string.

To print the pairing string again later, run `sudo hostvane pair`.

```
hostvane://192.168.1.20:9640?token=…&fp=sha256:…
```

The pairing string carries the API token, so treat it like a password. `sudo ./install.sh --uninstall [--purge]` removes everything.

## Add the host to Home Assistant

1. Install the integration. In HACS, add this repository as a custom repository of type *Integration*, install **hostvane**, then restart Home Assistant.
2. Go to **Settings → Devices & services → Add integration → hostvane**.
3. Paste the pairing string.

Each host becomes one device, named after its short hostname, so entity ids look like `sensor.myhost_cpu_usage`. What gets created:

- **Enabled by default:** status (see below), CPU usage and iowait, 1- and 15-minute load, memory usage, swap usage (only when the host has swap), boot time, usage for each filesystem, receive and send rate for each interface, the CPU temperature, and the kernel release.
- **Disabled by default:** everything else, such as per-state CPU, memory in bytes, free space, interface error and drop counters, and every other temperature.

Filesystems and interfaces that appear later get entities without a reload.

### Status: asleep is not dead

`sensor.<host>_status` is one of these:

| State | Meaning | Other sensors |
|---|---|---|
| `online` | The agent answers. | Live |
| `asleep` | The host announced it was going to sleep. | Keep their last readings (an option) |
| `rebooting` | The host announced a reboot. After 15 minutes of silence it becomes `offline`. | Unavailable |
| `stopped` | The host is shutting down, or the agent service was stopped. | Unavailable |
| `offline` | The agent stopped answering without saying why. | Unavailable |

Home Assistant keeps one long-poll request open to each agent. The agent answers it the moment something happens, so these changes show within a second rather than at the next poll. A suspend is announced by the sleep hook that `install.sh` puts in place for elogind or systemd. While a host sleeps, HA polls it only every 5 minutes and doesn't log a connection error for each attempt. It notices the wake-up within about 10 seconds. If HA restarts while a host is asleep, the host comes back as asleep with its last readings.

The poll interval defaults to 30 s and can be set from 10 to 600 s in the integration's options. Rates are averaged over exactly one interval, so a reading is never a stale or partial average.

If the agent's state directory is wiped, the token and certificate change, and Home Assistant asks you to pair again. If the host moves to a new address, use **Reconfigure** with a fresh pairing string.

## Configuration

Every setting is optional. [`contrib/hostvane.toml`](contrib/hostvane.toml) lists them all with their defaults. The usual ones are:

- `listen`: default `[::]:9640`.
- Filesystem and interface include/exclude globs.
- Sampling intervals.

## API

All responses are JSON. Every route except `/v1/health` needs an `Authorization: Bearer <token>` header.

| Route | Returns |
|---|---|
| `GET /v1/health` | `{"status":"ok","api":1}`: nothing about the host |
| `GET /v1/info` | Identity (hostname, OS, kernel, hardware, boot id) and the inventory of filesystems, interfaces and temperature sensors |
| `GET /v1/metrics?window=30` | Every reading. Rates are averaged over `window` seconds (5–900) |
| `GET /v1/events?instance=I&since=N&timeout=55` | Long-poll. Answers as soon as there is an event newer than `since`, or after `timeout` seconds (at most 120). Events are `started`, `stopping` (with `reason`: `reboot`, `shutdown` or `service`), `suspend` and `resume` (with `slept`). A missing or old `instance` means the agent restarted since: the answer is marked `reset` and carries every event it still holds. `suspending` is true between a suspend announcement and the actual sleep. |

```sh
curl --cacert /var/lib/hostvane/cert.pem -H "Authorization: Bearer $(sudo cat /var/lib/hostvane/token)" \
     https://localhost:9640/v1/metrics?window=60
```

`hostvane notify suspend|resume` is what the sleep hook runs. It talks to the agent over the Unix socket `/run/hostvane/control.sock`, which only root and the agent's own user may use. It waits at most 1.5 s for Home Assistant to receive the event and always exits 0, so it can never hold up a suspend.

`hostvane check` takes one sample and prints what the API would return, without starting a server.

## License

MIT
