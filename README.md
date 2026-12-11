# hostvane

A tiny Linux host-metrics agent and a Home Assistant integration to read it.

The agent is one Rust binary that uses about 5 MB of RAM and almost no CPU. It reads `/proc` and `/sys` directly and serves a small JSON API over TLS 1.3. That TLS includes the X25519MLKEM768 post-quantum hybrid. Home Assistant polls the API, pinning the agent's certificate and authenticating with a token.

> **Status:** early development. The agent API is at v1; the integration is in progress.

## What it reports

- CPU usage, user, system, iowait and steal, averaged over the exact window the caller asks for. Iowait is not counted as busy.
- Load averages.
- Memory and swap.
- Usage of each real filesystem. Bind mounts are reported once; container, kubelet and pseudo filesystems are skipped.
- Throughput, errors and drops for each physical network interface. Per-container `veth`, `lxc` and `cilium` interfaces are skipped, so they don't pile up entities.
- Every hwmon temperature, with the CPU package reading marked.
- Boot time and uptime.
- Suspend and resume. A machine that sleeps is told apart from one that died, and no rate is ever averaged across a sleep.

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
- prints the pairing string.

To print the pairing string again later, run `sudo hostvane pair`.

```
hostvane://192.168.1.20:9640?token=…&fp=sha256:…
```

The pairing string carries the API token, so treat it like a password. `sudo ./install.sh --uninstall [--purge]` removes everything.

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

```sh
curl --cacert /var/lib/hostvane/cert.pem -H "Authorization: Bearer $(sudo cat /var/lib/hostvane/token)" \
     https://localhost:9640/v1/metrics?window=60
```

`hostvane check` takes one sample and prints what the API would return, without starting a server.

## License

MIT
