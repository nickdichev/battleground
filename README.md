# Battleground

> [!WARNING]
> **This is personal, vibecoded software.** It's public only so I can
> `nix run` it across my own machines. It's not supported, may change or break
> without notice, and I'm not taking contributions (issues or PRs). You're
> welcome to fork it and adjust it however you like.

A canvas of terminals for running coding agents, and `bgr`, its command line.
The terminals are [herdr-core](https://github.com/herdrdev/herdr) sessions;
the macOS app lays them out on a zoomable canvas, and `bgr` lets agents (and
me) spawn, read, wait on and message them.

## Install

```sh
nix run github:nickdichev/battleground -- --help        # bgr (Linux); the app on macOS
nix profile install github:nickdichev/battleground#bgr  # just bgr, any platform
```

The app (`#battleground`) builds only on aarch64-darwin. `bgr` builds on
x86_64-linux, aarch64-linux and aarch64-darwin.

## Use

```sh
bgr guide     # how agents work with Battleground: start here
bgr --help
```

## Develop

The dev shell is [devenv](https://devenv.sh) (`devenv shell`, or direnv).
`cargo build -p battleground-cli` builds `./target/debug/bgr`. The tests start
their own herdr-core, so `hc` (0.1.23 or later) must be on `PATH`. The dev
shell provides the pinned one and sets `BG_REQUIRE_HC=1`, so a test that
cannot find `hc` fails; outside it, such tests skip and pass.

`just lint` (fmt and clippy), `just test` (every test, a skip failing) and
`just check` (the flake checks: Nix builds of `bgr`, the app on a Mac,
clippy, fmt, docs and the unit tests) are the checks to run before a pull
request; there is no CI yet.

- [AGENTS.md](AGENTS.md): rules and commands for coding agents.
- [docs/architecture/](docs/architecture/README.md): how the code works today.
- [docs/development.md](docs/development.md), [docs/testing.md](docs/testing.md),
  [docs/rust-conventions.md](docs/rust-conventions.md).
- `docs/design/`: design notes, written as proposals.

## License

[MIT](LICENSE)
