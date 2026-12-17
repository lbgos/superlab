# Superlab

**Your homelab in one native Linux app.**

Spot a nearly full storage pool, check the latest backup and open the runbook beside it. Superlab brings your fleet, storage, backups, local AI models, Home Assistant and Markdown notes into a fast, dense workspace. An embedded browser and T3 Code workspace keep the tools you need a keystroke away.

![Fleet view with synthetic hosts and guests](docs/fleet.png)

- Track CPU, memory and network traffic across hosts, VMs and containers.
- Find crowded pools and see which guests missed a backup.
- Inspect GPU memory and load or unload local models.
- Follow Home Assistant sensor history and control devices.
- Search notes and fleet records together. Open a second pane to keep both in view.

![Storage view with synthetic pools](docs/storage.png)

## Run locally

Use Linux, current stable Rust, a C/C++ toolchain, CMake and pkg-config. The desktop app needs X11 or Wayland. Install Chromium for embedded browsing.

```sh
cargo build --locked --release
cargo build --locked --release --manifest-path prototypes/native/Cargo.toml
./target/release/superlab
```

In another terminal, start the desktop app.

```sh
./prototypes/native/target/release/superlab-native --hub-origin http://127.0.0.1:8080
```

Sign in with the admin token the hub creates in `data/admin-token`. A web console is also available at <http://127.0.0.1:8080>.

Enable optional tools in **Settings → Mods**. The hub starts with this machine. Set `SUPERLAB_NOTES_ROOT` to a Markdown directory or `SUPERLAB_STATUS_CONFIG` to a private JSON file (mode 0600) for more sources. Run `./target/release/superlab --help` for options.

## License

Superlab code is MIT licensed. Bundled assets retain their own licenses. See [third-party notices](THIRD_PARTY.md).
