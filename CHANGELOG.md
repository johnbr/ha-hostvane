# Changelog

## [0.13.0](https://github.com/johnbr/ha-hostvane/compare/v0.12.0...v0.13.0) (2026-12-31)


### Features

* Intel GPUs, engine by engine, and GPU readings every second while a card is live ([#40](https://github.com/johnbr/ha-hostvane/issues/40)) ([536b101](https://github.com/johnbr/ha-hostvane/commit/536b101c1fd32c6e9e404c6ed13811e0fee08b6d))

## [0.12.0](https://github.com/johnbr/ha-hostvane/compare/v0.11.0...v0.12.0) (2026-12-30)


### Features

* **card:** the package line opens by itself while packages are being installed, and closes after ([#38](https://github.com/johnbr/ha-hostvane/issues/38)) ([d898d8c](https://github.com/johnbr/ha-hostvane/commit/d898d8c88fb706a14484c26489219d0b6eaf0cc7))

## [0.11.0](https://github.com/johnbr/ha-hostvane/compare/v0.10.0...v0.11.0) (2026-12-30)


### Features

* show what portage, apt or dnf is installing, as a line on the card and a binary sensor ([#36](https://github.com/johnbr/ha-hostvane/issues/36)) ([46dee62](https://github.com/johnbr/ha-hostvane/commit/46dee6235d3bcabc55cbe5533544a5a4dd13c61e))

## [0.10.0](https://github.com/johnbr/ha-hostvane/compare/v0.9.0...v0.10.0) (2026-12-30)


### Features

* **card:** an optional button to suspend or wake the host, held and then confirmed ([#34](https://github.com/johnbr/ha-hostvane/issues/34)) ([2adf700](https://github.com/johnbr/ha-hostvane/commit/2adf7001214271414c1e79cbdfbd3e1a2b143caf))

## [0.9.0](https://github.com/johnbr/ha-hostvane/compare/v0.8.1...v0.9.0) (2026-12-30)


### Features

* a Live button on the card, with a reading every second that entities and the recorder never see ([#32](https://github.com/johnbr/ha-hostvane/issues/32)) ([df22f5b](https://github.com/johnbr/ha-hostvane/commit/df22f5bb3abaa111de66eb799a37b89bd14191bd))

## [0.8.1](https://github.com/johnbr/ha-hostvane/compare/v0.8.0...v0.8.1) (2026-12-23)


### Bug Fixes

* never pass full command lines to the card, and accept plain-HTTP pairing only on loopback; README leads with HACS and matches today's entities and card ([#26](https://github.com/johnbr/ha-hostvane/issues/26)) ([da42e6d](https://github.com/johnbr/ha-hostvane/commit/da42e6d754311657f55e18ec9fa9b49f030838d9))

## [0.8.0](https://github.com/johnbr/ha-hostvane/compare/v0.7.0...v0.8.0) (2026-12-22)


### Features

* **card:** Disks and UPS fold behind Show more by default; their alerts still show at the top ([#24](https://github.com/johnbr/ha-hostvane/issues/24)) ([8ee4dde](https://github.com/johnbr/ha-hostvane/commit/8ee4dde4892a98cffea1d17a40aafbd142bdfd84))

## [0.7.0](https://github.com/johnbr/ha-hostvane/compare/v0.6.1...v0.7.0) (2026-12-22)


### Features

* UPSes from NUT — the agent reads upsd itself, HA gets per-UPS sensors and a push on power loss, and the card gains a UPS fold ([#22](https://github.com/johnbr/ha-hostvane/issues/22)) ([3a4d355](https://github.com/johnbr/ha-hostvane/commit/3a4d355bc5b4483b71904e2e9474eabacb210b82))

## [0.6.1](https://github.com/johnbr/ha-hostvane/compare/v0.6.0...v0.6.1) (2026-12-22)


### Bug Fixes

* **card:** self-test ages read "4 h ago" / "3 d ago", not "4h 0m ago" ([#20](https://github.com/johnbr/ha-hostvane/issues/20)) ([de7c1fe](https://github.com/johnbr/ha-hostvane/commit/de7c1fee1cf6868a529844d0e3013259bfe49ece))

## [0.6.0](https://github.com/johnbr/ha-hostvane/compare/v0.5.1...v0.6.0) (2026-12-22)


### Features

* disk health (SMART) from a root helper; the card's Disks fold shows it ([#18](https://github.com/johnbr/ha-hostvane/issues/18)) ([839579c](https://github.com/johnbr/ha-hostvane/commit/839579c92087d6b7df14999574b165500f0be8d0))

## [0.5.1](https://github.com/johnbr/ha-hostvane/compare/v0.5.0...v0.5.1) (2026-12-19)


### Bug Fixes

* **agent:** count short-lived processes in the top CPU list ([#11](https://github.com/johnbr/ha-hostvane/issues/11)) ([1075acf](https://github.com/johnbr/ha-hostvane/commit/1075acf544c8bb307e0b21bd946fdc3f9f0866fe))

## [0.5.0](https://github.com/johnbr/ha-hostvane/compare/v0.4.0...v0.5.0) (2026-12-19)


### Features

* **card:** every section under the CPU and memory tiles folds to a one-line summary ([#8](https://github.com/johnbr/ha-hostvane/issues/8)) ([dba77ce](https://github.com/johnbr/ha-hostvane/commit/dba77ce63aa5008b6c0e53d0149f98b3f0e544ef))

## [0.4.0](https://github.com/johnbr/ha-hostvane/compare/v0.3.0...v0.4.0) (2026-12-18)


### Features

* a Lovelace card for each host, with 10-second chart history and a CPU peak sensor ([#6](https://github.com/johnbr/ha-hostvane/issues/6)) ([9ac5fcf](https://github.com/johnbr/ha-hostvane/commit/9ac5fcfa04e21b061d0f1f5aa5e2719bde701fe3))

## [0.3.0](https://github.com/johnbr/ha-hostvane/compare/v0.2.0...v0.3.0) (2026-12-15)


### Features

* release binaries, .deb, .rpm and a Gentoo overlay ([b2f3155](https://github.com/johnbr/ha-hostvane/commit/b2f31557a53737d11a2f67131675963721aa7f85))

## [0.2.0](https://github.com/johnbr/ha-hostvane/compare/v0.1.0...v0.2.0) (2026-12-14)


### Features

* hostvane agent v1 API — CPU, load, memory, filesystems, network, temperatures, suspend-aware rate windows, TLS 1.3 with token auth, OpenRC/systemd service and installer ([5fc14a8](https://github.com/johnbr/ha-hostvane/commit/5fc14a899fd21137f5196d50f0c7b44d956058e9))
