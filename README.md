# hostvane

A tiny Linux host-metrics agent and a Home Assistant integration to read it.

The agent is one Rust binary that uses about 5 MB of RAM and almost no CPU. It reads `/proc` and `/sys` directly and serves a small JSON API over TLS 1.3. That TLS includes the X25519MLKEM768 post-quantum hybrid. Home Assistant polls the API, pinning the agent's certificate and authenticating with a token.

It has two parts, and you need both: the **agent** on each Linux host you want to watch, and the **integration** in Home Assistant (2026.9 or later), which includes a dashboard card.

1. [Install the integration](#install-the-integration) from HACS.
2. [Install the agent](#install-the-agent) on each host.
3. [Add the host](#add-the-host-to-home-assistant) by pasting the pairing string the agent prints.

<p align="center">
  <img src="docs/images/card-default-light.png" alt="The hostvane card for a server, light theme" width="380">
  <img src="docs/images/card-default-dark.png" alt="The hostvane card for a workstation, dark theme" width="380">
</p>

## What it reports

- CPU usage, user, system, iowait and steal, averaged over the exact window the caller asks for. Iowait is not counted as busy. Also the CPU peak: the highest 10-second reading within that window.
- A day of 10-second history for CPU, iowait, memory and each interface's traffic, kept in memory for charts.
- Load averages.
- Memory and swap.
- Usage of each real filesystem. Bind mounts are reported once; container, kubelet and pseudo filesystems are skipped.
- Throughput, errors and drops for each physical network interface. Per-container `veth`, `lxc` and `cilium` interfaces are skipped, so they don't pile up entities.
- Every hwmon temperature, with the CPU package reading marked.
- Boot time and uptime.
- Suspend and resume, start and shutdown, pushed to Home Assistant as they happen. A machine that sleeps is told apart from one that died, and no rate is ever averaged across a sleep.
- The top processes by CPU and by memory, with their users, and counts of running, blocked (D) and zombie tasks. Interpreters are named by what they run: `hass (python3.14)`.
- **Hung tasks:** any task stuck in uninterruptible sleep, without a single context switch, for 90 s. It is announced to Home Assistant at once, without waiting for the next poll. This works on kernels built without `CONFIG_DETECT_HUNG_TASK`.
- Pressure stall information (CPU, memory and I/O), see [below](#pressure-stall-information).
- Swap-in and swap-out traffic, major faults and OOM kills.
- Busy time and throughput for each whole disk, including md and dm devices.
- Each physical disk's SMART health, see [below](#disk-health-smart): ok, warning or failing, with the reasons, plus temperature, wear and the last self-test.
- CPU, memory and memory pressure of chosen cgroups: Docker, Kubernetes, or a single service.
- Whether each service that starts at boot is running, from OpenRC's or systemd's own files. Under OpenRC, a supervised daemon that died is reported as `crashed`.
- NVIDIA and AMD GPUs: utilization, memory, temperature and power. Intel GPUs: utilization, in total and per engine (3D, video, copy).
- UPSes served by NUT, see [below](#ups-nut): on mains or on battery, charge, runtime, load, power and voltages, with a push the moment the power fails.
- Clock synchronization as the kernel sees it (`adjtimex`). Also, as diagnostics: open files, the conntrack table and EDAC memory errors.
- Optionally, all of it in the Prometheus text format at `/metrics`.

The process scan, the GPU reading and everything else each run on their own thread. A read that blocks in the kernel, for example a wedged GPU driver or a hung NFS mount, stalls only that collector, and the API keeps answering. The agent never reads a command line (`/proc/<pid>/cmdline`, the read that takes the process's memory lock) for a task in D state or a kernel thread.

### Pressure stall information

PSI tells you how much of the time work was waiting for CPU, memory or I/O. It is often a better health signal than usage. Most distribution kernels have it. Kernels built with `CONFIG_PSI_DEFAULT_DISABLED=y`, Gentoo's default among them, switch it off unless the kernel command line includes `psi=1`. Without PSI the agent reports `"pressure_status": "unavailable"`, and Home Assistant shows a repair notice for that host. After a reboot with `psi=1`, the pressure sensors appear on their own.

### Disk health (SMART)

Reading SMART needs root, and the agent never runs as root. So a small helper does it: `hostvane smart`, run as root by the `hostvane-smart.timer` systemd timer, or by the `hostvane-smart` OpenRC service. Every 30 minutes it runs `smartctl` (from smartmontools) on each physical disk and writes a summary to `/var/lib/hostvane/smart.json`, which the agent serves. A disk in standby isn't woken; it keeps its last reading, marked asleep. Run `sudo hostvane smart` to check by hand.

The verdict uses only what each drive reports, so it means the same on any host:

| | |
|---|---|
| **Failing** | The drive's own SMART check failed; an attribute is failing now; pending or offline-uncorrectable sectors; the last self-test failed; an NVMe critical warning (other than temperature). |
| **Warning** | Reallocated sectors; interface CRC errors (often a cable); NVMe media errors; 90 % or more of rated endurance used, or spare below its threshold; hotter than the drive's own limit (or 55 °C for a hard disk, 70 °C for an SSD, when it doesn't state one). |

An aborted self-test is not a failure: suspending or rebooting a host aborts one routinely. The helper doesn't start self-tests; smartd can schedule them.

In Home Assistant each disk gets a health sensor, and the host a **Disk health** problem sensor that turns on when any disk warns or fails. Disk temperatures are sensors too, off by default. Without smartmontools there are simply no SMART readings.

### Package installs

The agent reports what portage, apt or dnf is installing right now, and when the last run ended. It reads the logs they write anyway: it runs nothing, takes no lock, and never reports a command line. An idle host costs a look at two or three files' sizes every 2 seconds.

| | Progress | Time left | Read from |
|---|---|---|---|
| **portage** | Package n of m, its phase and how long it has been building | From how long each package took last time | `/var/log/emerge.log` and portage's resume list |
| **apt** | Package n of m while unpacking, then while configuring | – | `/var/log/apt/history.log`, `/var/log/dpkg.log` |
| **dnf** | Package n of m, after the downloads | – | `/var/log/dnf5.log`, or `dnf.log` and `dnf.rpm.log` |

A bare `dpkg -i` or `rpm -U` isn't reported, and dnf4 (Red Hat 9 and older) only when its messages are in English.

**On Gentoo, the agent joins the `portage` group**, because only that group may read `emerge.log`. `install.sh` and the Gentoo package both see to it. That group can also write to portage's build directory (`/var/tmp/portage`) and ccache, so somebody who took over the agent could tamper with a build that root installs. The systemd service makes both read-only for the agent; OpenRC has no such protection. To leave it out, set `enabled = false` under `[packages]` in `hostvane.toml` before running `install.sh`, or `ACCT_USER_HOSTVANE_GROUPS="hostvane video"` in `make.conf` for the Gentoo package.

In Home Assistant this is an **Installing packages** binary sensor, with the progress in its attributes, and a line on [the card](#the-card).

### GPUs

AMD GPUs are read from sysfs. NVIDIA GPUs are read by running `nvidia-smi`, once a minute by default. Loading NVML into the agent would cost about 22 MB of memory that is never given back, and each `nvidia-smi` run takes about 15 ms of CPU. The agent's user needs the group that owns `/dev/nvidiactl`, usually `video`; `install.sh` adds it. If `nvidia-smi` hangs in a wedged driver, the agent keeps the stuck process and starts no others until it exits.

Intel GPUs with the `i915` driver, which is most of them, are read from the driver's own counters, as `intel_gpu_top` does: how busy each engine (3D, video, copy and so on) has been. The GPU's utilization is that of its busiest engine. Reading the counters doesn't keep the GPU awake. They have no reading for memory or temperature, as an integrated GPU shares the processor's. There's none for power either: the processor's meter for it proved wrong on an Intel N100. The newer `xe` driver isn't supported yet.

Only a process with the `CAP_PERFMON` capability may open those counters, so on a host with an Intel GPU the agent starts with it. It opens them first of all, then gives the capability up for good, before it listens on the network. `install.sh` and the `.deb` and `.rpm` packages see to it: under systemd with a drop-in, `/etc/systemd/system/hostvane.service.d/intel-gpu.conf`, and under OpenRC by marking the binary with `setcap cap_perfmon=p`. The Gentoo package marks the binary too; under systemd it tells you how to add the drop-in. `[gpu] enabled = false` leaves it all out, and so does having no Intel GPU.

### UPS (NUT)

The agent reads every UPS that [NUT](https://networkupstools.org/) serves, by talking to `upsd` on `127.0.0.1:3493`. It uses NUT's own `LIST UPS` and `LIST VAR` commands, which need no login, so there's no password to configure and nothing it does can change a UPS. If nothing listens there, the host simply has no UPS. To read a UPS another machine serves, add that machine to `[ups] servers`.

The agent checks every 10 seconds. When a UPS changes state, for example going onto battery or coming back to mains, it tells Home Assistant at once instead of waiting for the next poll. Each UPS gets a status sensor (on mains, on battery, battery low, not reporting), battery charge, runtime, load, power and input voltage, plus a problem sensor that's on while it is on battery or reports a fault: replace battery, overload, bypass, an alarm or a failed self-test. Output and battery voltage and input frequency are there too, off by default.

## Install the integration

### HACS

1. Open HACS in Home Assistant and search for **hostvane**.
2. Download it, then restart Home Assistant.

If it doesn't show up in the search yet, add `https://github.com/johnbr/ha-hostvane` as a custom repository in HACS first (type **Integration**, if it asks).

### Manual

Copy `custom_components/hostvane` from the [latest release](https://github.com/johnbr/ha-hostvane/releases/latest)'s source into the `custom_components` folder of your Home Assistant configuration, then restart Home Assistant.

## Install the agent

Each [release](https://github.com/johnbr/ha-hostvane/releases) has the agent for x86_64 and aarch64 (arm64) Linux in four forms. The binary is statically linked, so the same one runs on any distribution, glibc or musl. `SHA256SUMS` lists every file's checksum.

### Debian and Ubuntu

```sh
sudo apt install ./hostvane_*_amd64.deb      # or _arm64.deb
sudo hostvane pair
```

The package starts the agent straight away, as Debian services do.

### Red Hat, Rocky, Alma, CentOS Stream and Fedora

```sh
sudo dnf install ./hostvane-*.x86_64.rpm     # or .aarch64.rpm
sudo systemctl enable --now hostvane hostvane-smart.timer
sudo hostvane pair
```

Both packages install the binary to `/usr/bin`, a systemd service and sleep hook, the [disk health](#disk-health-smart) timer (they recommend smartmontools), and `/etc/hostvane/hostvane.toml`. They also create the `hostvane` user, adding it to the GPU group when there's an NVIDIA card. When avahi is installed, they announce the agent over mDNS. Removing the package stops the agent. `apt purge` also deletes the token, the certificate and the user; after `dnf remove` these stay, so a reinstall pairs as before.

### Gentoo

`hostvane-<version>-gentoo-overlay.tar.gz` is a small overlay: `app-admin/hostvane`, which builds from source, plus its user and group packages. Its Manifests are included.

```sh
sudo mkdir -p /var/db/repos/hostvane
sudo tar -C /var/db/repos/hostvane -xzf hostvane-*-gentoo-overlay.tar.gz
printf '[hostvane]\nlocation = /var/db/repos/hostvane\n' | sudo tee /etc/portage/repos.conf/hostvane.conf
echo '*/*::hostvane ~amd64' | sudo tee -a /etc/portage/package.accept_keywords/hostvane   # ~arm64 on arm64
sudo emerge app-admin/hostvane
sudo rc-update add hostvane default && sudo rc-service hostvane start   # or: systemctl enable --now hostvane
sudo rc-update add hostvane-smart default && sudo rc-service hostvane-smart start   # disk health; or: systemctl enable --now hostvane-smart.timer
sudo emerge --config app-admin/hostvane
```

`emerge --config` announces the agent over mDNS when avahi is installed, and prints the pairing string.

### Any other Linux: the release archive

```sh
tar xf hostvane-*-x86_64-linux.tar.gz && cd hostvane-*/     # or -aarch64-linux
sudo ./install.sh
```

From source (Rust 1.88 or later):

```sh
cargo build --release --manifest-path agent/Cargo.toml
sudo ./install.sh agent/target/release/hostvane
```

`install.sh` does the following:

- creates a `hostvane` system user;
- installs the binary to `/usr/local/bin`;
- writes `/etc/hostvane/hostvane.toml` (only if it doesn't exist yet);
- adds and starts a systemd or OpenRC service, and the root helper for [disk health](#disk-health-smart);
- installs a sleep hook for elogind or systemd, so a suspend shows in Home Assistant as `asleep`;
- prints the pairing string.

`sudo ./install.sh --uninstall [--purge]` removes everything.

### The pairing string

To print the pairing string again later, run `sudo hostvane pair`.

```
hostvane://192.168.1.20:9640?token=…&fp=sha256:…
```

The pairing string carries the API token, so treat it like a password.

## Add the host to Home Assistant

1. Go to **Settings → Devices & services → Add integration** and choose **hostvane**. A host that announces itself over mDNS is already listed there as discovered.
2. Paste the pairing string from `sudo hostvane pair`.

Each host becomes one device, named after its short hostname, so entity ids look like `sensor.myhost_cpu_usage`. What gets created:

- **Enabled by default:**
  - status (see below), boot time and kernel release;
  - CPU usage, CPU peak, iowait, 15-minute load and CPU temperature;
  - memory usage, swap usage and OOM kills;
  - CPU, memory and I/O pressure;
  - usage of each filesystem, health of each disk, and traffic for each interface;
  - process count, blocked tasks, and the top process by CPU and by memory;
  - each GPU's utilization, memory, temperature and power;
  - each UPS's status, charge, runtime, load, power and input voltage;
  - CPU and memory of each reported cgroup;
  - corrected and uncorrected memory errors, on hardware that reports them;
  - problem sensors for hung tasks, services, disk health, the clock and each UPS;
  - whether [packages are being installed](#package-installs).
- **Disabled by default:** the finer detail, such as 1- and 5-minute load, user, system and steal CPU, memory in bytes, free space, disk throughput and busy time, interface errors and drops, full-stall pressure, swap traffic, one sensor per service, and every other temperature.

A host only gets entities for what it has: no GPU, UPS, swap or SMART data means no such sensors.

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

The poll interval defaults to 60 s, as Glances' did (each fast reading changes on nearly every poll, so the interval sets the recorder load) and can be set from 10 to 600 s in the integration's options. Rates are averaged over exactly one interval, so a reading is never a stale or partial average.

If the agent's state directory is wiped, the token and certificate change, and Home Assistant asks you to pair again. If the host moves to a new address, use **Reconfigure** with a fresh pairing string.

### Live readings

The card's **Live** button shows CPU, load, memory, network, disk, pressure, cgroup and GPU readings every second, with the last five minutes in its charts. Everything else (processes, temperatures, filesystems, the UPS) keeps its own pace. Where `nvidia-smi` is slow, as it is without `nvidia-persistenced` on a GPU nothing else uses, GPU readings come less often, so that they take no more than a twentieth of the time. GPUs need agent 0.13 or later for this.

- **Nothing is recorded.** Live readings go only to the cards that asked. Entities, their averages and the recorder carry on at the poll interval as if nobody were watching.
- **It ends by itself:** after ten minutes, when the page is hidden, or when the host stops answering. It isn't remembered across page loads.
- **It costs the host little.** The agent samples every second instead of every five, only while somebody watches: about 0.2% of one core on an Intel N100. An NVIDIA GPU adds a run of `nvidia-smi` each second, 2-3% of one core on a desktop. However many cards are live, each host is asked once a second.

An agent from before this feature can't sample faster on request. Its live readings come every 5 seconds, and the button says so.

### Who can see what

Like any entity state, a host's readings, including its process names and their users, are visible to every user who can log in to Home Assistant. Full command lines never are: even with `names = "full"`, they stay in the agent's own API.

### Removing it

Delete the host under **Settings → Devices & services → hostvane**, then remove the agent: `sudo apt purge hostvane`, `sudo dnf remove hostvane`, `sudo emerge --deselect app-admin/hostvane && sudo emerge --depclean app-admin/hostvane`, or `sudo ./install.sh --uninstall --purge`.

## The card

The integration ships a Lovelace card; there is nothing else to install. Add
it from the card picker ("hostvane host") and choose a host, or in YAML:

```yaml
type: custom:hostvane-card
device_id: 0123456789abcdef0123456789abcdef
```

By default it shows CPU and memory tiles with charts of the last six hours,
then network, filesystems and processes as folds: each is one line with a
summary (the total traffic, the fullest filesystem, the top process) that opens
to the detail on a tap.
Network starts open. The processes fold opens to the top ten, sortable by CPU
or memory. **Show more** adds folds for disks, the UPS, pressure, temperatures,
GPUs, cgroups, services and system details, summarised the same way. The disks
fold shows the disks' health and total read and write rate, and opens to each
disk's SMART health, model, temperature, age, wear, last self-test and
activity, with any other block devices (md, dm) below; idle ones fold away. The
UPS fold, on a host with one, shows whether it is on mains or battery with its
charge, runtime and load, and opens to charge and load bars, power, voltages
and the last self-test. With `packages` among
the card's `sections`, the package manager's progress appears while it runs,
and only then; without it, it is under **Show more**, which also has the last
run. It opens to the detail by itself and closes when the run ends or the host
goes to sleep; a tap closes it for that run. Each browser remembers which of
the other folds it left open, per host. Problems (hung
tasks, failed services, a failing disk, a UPS on battery or needing a new
battery, an unsynchronised clock) always show at the top.

| Show more, every fold closed | The process list, sortable by CPU or memory |
|---|---|
| <img src="docs/images/card-more-dark.png" alt="Show more: every section folded to its one-line summary" width="380"> | <img src="docs/images/card-processes-light.png" alt="The processes fold open to the top ten by CPU" width="380"> |
| **Disk health and the UPS open** | **GPU and temperatures open** |
| <img src="docs/images/card-disks-light.png" alt="Each disk's SMART health, model, temperature and activity, and a UPS with its charge and load" width="380"> | <img src="docs/images/card-gpu-dark.png" alt="An NVIDIA GPU with its own chart, and every temperature sensor" width="380"> |

The screenshots use real readings from two hosts, with host, user, mount and
process names changed.

| Option | Default | |
|---|---|---|
| `device_id` | required | The host's device. |
| `name` | the entry's title | |
| `hours_to_show` | `6` | Chart history, 1-168 hours. |
| `process_count` | `10` | Rows in the expanded process list, 3-50. |
| `sections` | `[cpu, memory, network, storage, processes]` | Sections always shown (`storage` is the Filesystems fold). Others: `packages`, `disks`, `ups`, `pressure`, `temperatures`, `gpu`, `cgroups`, `services`, `system`. |
| `show_more` | `true` | Whether **Show more** reveals the other sections. |
| `expanded` | `[network]` | Folds open until a browser chooses otherwise; a browser that has tapped a fold keeps its own choice. Not `packages`, which is open while packages are being installed. |
| `network` | the first interface | Which interface to chart. |
| `network_unit` | `bits` | `bits` or `bytes` per second. |
| `power_switch` | none | A switch that suspends and wakes this host: see [Suspend and wake](#suspend-and-wake). |

The card reads the host's live readings from the integration, so it shows
readings whose entities are disabled. Its CPU, memory and network charts use
the agent's 10-second readings for the last day: the integration fetches the
new ones with each poll and keeps them in memory, never in the recorder, so
they cost no database rows. Anything older (a longer `hours_to_show`, or the
time before the agent was installed) comes from the recorder history of the
CPU, memory and network entities, so those must be enabled for it to appear.

**Live**, beside the host's status, shows a reading every second for up to ten
minutes: see [Live readings](#live-readings).

### Suspend and wake

With `power_switch` set, the card has a button near the top: **Suspend** while the host is up, **Wake** while it sleeps. A tap does nothing; press and hold it, then confirm. Without the option there is no button.

hostvane only reads the host, so the switch is yours to provide. Turning it off must suspend the host, and turning it on must wake it, as Home Assistant's [Wake on LAN switch](https://www.home-assistant.io/integrations/wake_on_lan/) does with a `turn_off` action:

```yaml
switch:
  - platform: wake_on_lan
    name: my_host
    mac: "00:11:22:33:44:55"
    host: 192.0.2.10
    turn_off:
      action: shell_command.suspend_my_host
```

```yaml
type: custom:hostvane-card
device_id: 0123456789abcdef0123456789abcdef
power_switch: switch.my_host
```

The button follows the host's [status](#status-asleep-is-not-dead), so it changes within a second of a suspend. When the host is stopped or offline, it goes by the switch's state.

## Configuration

Every setting is optional. [`contrib/hostvane.toml`](contrib/hostvane.toml) lists them all with their defaults. The usual ones are:

- `listen`: default `[::]:9640`.
- Filesystem, interface and disk include/exclude globs.
- Sampling intervals.
- `[cgroups] paths`: which cgroups to report, for example `openrc.postgresql-18` or `system.slice/nginx.service`.
- `[services] watch`: which services to watch, if not the ones that start at boot.
- `[smart]`: turn disk health off, change the OpenRC helper's interval, or leave disks out.
- `[ups] servers`: NUT servers to read, as `host:port` (default the local one); `exclude` leaves a UPS out.
- `[packages] enabled = false`: no [package installs](#package-installs), and no `portage` group.
- `[processes] names = "full"` to include full command lines in the agent's API. This is off by default, because command lines can carry passwords; Home Assistant never shows them.
- `prometheus = true` to serve `/metrics`.

Where avahi is installed, `install.sh` also announces the agent over mDNS as `_hostvane._tcp`. Home Assistant then offers the host for setup, and follows it to a new address if DHCP moves it. Pairing still needs the pairing string.

## API

All responses are JSON. Every route except `/v1/health` needs an `Authorization: Bearer <token>` header.

| Route | Returns |
|---|---|
| `GET /v1/health` | `{"status":"ok","api":1}`: nothing about the host |
| `GET /v1/info` | Identity (hostname, OS, kernel, hardware, boot id) and the inventory of filesystems, interfaces and temperature sensors |
| `GET /v1/metrics?window=30&history_since=T` | Every reading. Rates are averaged over `window` seconds (5–900). With `history_since` (a Unix time; `0` for all), also `history`: the 10-second points newer than `T`, as for `/v1/history` |
| `GET /v1/metrics?live=1` | The same, with the rates of the last second (`window` is ignored) and `"live": true`. GPUs are read again for it too, which `collectors.gpu_live` says. It answers with the agent's next sample, so asking again straight away gives every sample once. Each request keeps the agent sampling every second for the next 10 s |
| `GET /v1/history?since=T` | The 10-second points newer than `T` (at most a day), as columns: `t`, `cpu`, `iowait`, `memory` (percent) and per-interface `rx`/`tx` (bytes/s); `null` where a reading was missing |
| `GET /v1/processes?sort=cpu\|memory&state=D&limit=50` | The last process scan: every process (or those in one state), plus the hung tasks |
| `GET /metrics` | Prometheus text format, when `prometheus = true` |
| `GET /v1/events?instance=I&since=N&timeout=55` | Long-poll. Answers as soon as there is an event newer than `since`, or after `timeout` seconds (at most 120). Events are `started`, `stopping` (with `reason`: `reboot`, `shutdown` or `service`), `suspend`, `resume` (with `slept`), `hung_task` (with the task in `reason`), `ups` (with the change) and `packages` (a package run started, moved on or ended). A missing or old `instance` means the agent restarted since: the answer is marked `reset` and carries every event it still holds. `suspending` is true between a suspend announcement and the actual sleep. |

```sh
curl --cacert /var/lib/hostvane/cert.pem -H "Authorization: Bearer $(sudo cat /var/lib/hostvane/token)" \
     https://localhost:9640/v1/metrics?window=60
```

`hostvane notify suspend|resume` is what the sleep hook runs. It talks to the agent over the Unix socket `/run/hostvane/control.sock`, which only root and the agent's own user may use. It waits at most 1.5 s for Home Assistant to receive the event and always exits 0, so it can never hold up a suspend.

`hostvane check` takes one sample and prints what the API would return, without starting a server.

## License

MIT
