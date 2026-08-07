# packaging/

Service-manager units that keep `harnessd` alive across reboots (design doc §9).
`scripts/install.sh` installs the right one for your OS automatically; these are the
canonical templates and a manual-install reference.

| File | Platform | Install |
|---|---|---|
| `harnessd.service` | Linux (systemd) | `cp` to `~/.config/systemd/user/`, then `systemctl --user enable --now harnessd` |
| `net.harness.harnessd.plist` | macOS (launchd) | replace `USERNAME`, `cp` to `~/Library/LaunchAgents/`, then `launchctl load -w …` |

Both restart on failure. The daemon binds loopback/Tailscale only — never expose it
publicly. Check health with `curl http://127.0.0.1:8787/v1/health` or `harnessd doctor`.
