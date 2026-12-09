# cmp-voltage

> [!WARNING]
> cmp-voltage targets NVIDIA CMP HX cards (30HX, 40HX, 50HX, 70HX, 90HX, 170HX) and uses private NVIDIA driver interfaces. Hardware validation so far covers the CMP 40HX (`10de:1f0b`). Driver updates can affect tuning support. Unstable settings can crash the driver or hang the system. Use this tool at your own risk.

cmp-voltage is a desktop application and command-line tool for tuning NVIDIA CMP HX cards on Linux and Windows x64. It monitors voltage, clocks, power, temperature, fan speed, utilization and clock limits through the installed NVIDIA driver. It can change the board power limit, global core and memory offsets, clock bounds, and the graphics voltage/frequency curve.

## Why cmp-voltage exists

The project began with a CMP 40HX whose voltage controls were unavailable in the usual tuning tools on Windows and Linux. On Windows, these included MSI Afterburner and the NVIDIA App. Where the tools showed a voltage slider, it was greyed out. The voltage readout showed `0 mV`, and the V/F curve editor was unavailable.

cmp-voltage uses private NVAPI interfaces in the installed NVIDIA driver to read core voltage, edit the graphics V/F curve, and lock to a supported voltage point on both systems.

![cmp-voltage displaying CMP 40HX telemetry and tuning controls on Linux](docs/images/cmp-voltage-linux.png)

![Curve Editor comparing the current voltage/frequency curve with a flattened draft on Linux](docs/images/cmp-voltage-curve-editor-linux.png)

## Quick start

1. Download your platform's archive from GitHub Releases and extract it. If you have a source checkout, see [Build from source](docs/build.md).
2. Run `./cmp-voltage` on Linux or open `cmp-voltage.exe` on Windows. Start the GUI as a normal user. GPU writes and startup changes request administrator approval through polkit or UAC. Linux desktop writes need a running polkit authentication agent.
3. Select a card. Use **Named profiles → Save current** to keep a copy of the card's starting settings. To try a curve edit, open **Curve editor** and use **Test for 30 s**. **Keep** retains the result.

The archive also includes `cmp-ctl` (or `cmp-ctl.exe`) for diagnostics, scripting and profile management. Start with `cmp-ctl probe` and `cmp-ctl -i 0 status`, using the index returned by the probe.

## Documentation

- [Using the GUI and CLI](docs/usage.md) covers curve editing, the rollback timer, profiles, startup and reset.
- [Build and release](docs/build.md) covers local builds, tests, project layout and GitHub Actions.
- [Driver support and hardware validation](docs/hardware.md) records the controls checked on both platforms and the conditions behind the measurements.

## License

Copyright (C) 2026 Cyridd

[GPL-3.0-or-later](LICENSE).
