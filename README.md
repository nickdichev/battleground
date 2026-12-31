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
`cargo build -p battleground-cli` builds `./target/debug/bgr`; the tests start
herdr-core, so run them with `cargo test` inside the dev shell. Design notes
live in `docs/design/`.

## License

[MIT](LICENSE)
