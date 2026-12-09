# Using cmp-voltage

## Read the card

In the GUI, select a device in **Graphics card**. The theme button on the right of the header cycles between System, Light and Dark themes and saves the choice locally. The voltage trace covers the last 60 seconds. The readouts show board power, core and memory clocks, temperature, fan speed, GPU and memory utilization, and active clock-limit reasons reported by NVML. A dash indicates a missing reading. Hover over the voltage source to see the driver error, if any.

From an extracted Linux release archive, these commands show device details and save telemetry.

```sh
./cmp-ctl probe
./cmp-ctl probe --json
./cmp-ctl probe --all --json
./cmp-ctl -i 0 status
./cmp-ctl -i 0 status --json --samples 10 --interval-ms 1000
./cmp-ctl -i 0 status --csv --samples 120 --interval-ms 1000 > run.csv
```

On Windows, run the same subcommands with `.\cmp-ctl.exe`. Use the index shown by `probe`. A read-only probe reports driver and device information, private NVAPI interface availability and V/F curve grid counts. Pass `--json` for machine-readable output and `--all` to inspect any detected NVIDIA GPU in read-only mode. It can be run from a regular PowerShell.

`status --json` prints one JSON array per sample. CSV includes the Unix timestamp in milliseconds, GPU index, P-state, voltage, core and memory clocks, board power, power limit, GPU temperature, fan percentage, GPU and memory utilization, and active clock-limit reason flags. Missing CSV readings have empty fields. With multiple samples the CLI reuses the driver session.

## Power, offsets and V/F lock

In **Tuning profile**, select an INI preset or enter custom values. The GUI displays the limits reported for the selected card and previews **Apply settings**. Empty power and offset fields keep the current values. Leaving both clock bounds empty releases the graphics clock lock where supported.

In **Graphics V/F point**, choose a voltage listed by the driver and click **Apply V/F point**. Choose **Auto** and apply it to release the V/F lock. **Requested V/F lock** is the setting the driver reports. **Live core voltage** may be lower, including when the card is idle. This control writes the V/F mode separately from global offsets and NVML clock bounds.

```sh
./cmp-ctl -i 0 vf-points
sudo ./cmp-ctl -i 0 vf-lock 725
sudo ./cmp-ctl -i 0 vf-lock auto
sudo ./cmp-ctl -i 0 core-offset 80
```

Use a voltage listed for the selected card. Fractional values such as `718.75` are accepted. `core-offset` changes only the core offset and preserves the clock locks and power limit. For Windows writes, run the corresponding command in an administrator PowerShell.

## Curve editor

Open **Curve editor** beside **Graphics V/F point**. Click a point, then drag it vertically or enter a target in MHz. Hold **Shift** while dragging to move all points (or the selected range) together. **Flatten left** and **Flatten right** set lower- or higher-voltage points to the selected frequency. Use **Mark range** (or **Ctrl+click**) to select a voltage span, then apply **Shift -15**, **Shift +15**, or **Interpolate** across that span. **Undo** and **Redo** (or **Ctrl+Z** / **Ctrl+Y**) step through draft edits. A blue vertical line shows a manual V/F lock, edited points appear in orange, and the orange dot shows the latest measured operating point. Enable **Show stock** to overlay the zero-delta stock curve.

**Show history** overlays the operating points from the last 60 seconds. Larger and brighter purple dots indicate frequent points. Hover over a dot to see its sample count, its share of samples with both voltage and clock readings, and mean board power when available.

Unedited points follow the driver as it warms up. If a point you edited or the global core offset changes, review the differences. **Keep draft targets** retains your targets against the new readings. **Reload current** discards the draft. **Revert to opening curve** puts the original per-point offsets back into the draft.

- **Test for 15 / 30 / 60 s** applies and verifies the draft before starting the selected countdown. To test with the selected voltage locked, enable the checkbox beside the duration selector. **Keep** retains the verified settings. When the timer expires or the GUI closes, the separate writer restores the previous offsets and V/F lock. After a timed rollback with the GUI open, the draft remains available.
- **Apply curve** writes the edited points and verifies the boost table and edited frequencies. A failed write or readback triggers an attempt to restore the previous table.
- **Curve preset** saves a draft or loads per-point offsets from JSON through the **Save as…** and **Open…** file dialogs, or through the path field (**Save draft** requires a new file). The CLI uses the same format, which records slot, voltage in µV, frequency in kHz, and offset in kHz. It requires a matching voltage grid.

```sh
./cmp-ctl -i 0 vf-points --json > before.json
sudo ./cmp-ctl -i 0 curve-test 725
sudo ./cmp-ctl -i 0 curve-set 725 1350
sudo ./cmp-ctl -i 0 curve-apply before.json
```

`curve-test` is an immediate diagnostic that lowers one point by 15 MHz, verifies the table and restores it. `curve-set` takes an absolute frequency in MHz. `curve-apply` loads the saved offsets relative to the current global core offset. On Windows PowerShell 5.1, export a compatible JSON file with `.\cmp-ctl.exe -i 0 vf-points --json | Set-Content -Encoding ascii before.json`.

## Named profiles

Under **Named profiles**, enter a new name and click **Save current**. The saved profile contains the exact power limit in milliwatts, both global offsets, the curve offsets, the V/F lock, and optional NVML graphics clock bounds (written as profile version 2; version 1 files remain supported). Apply or keep any curve draft you want to include before saving. Use **Preview / apply…** to see the settings that will change and the number of curve offsets affected. **Update…** overwrites the selected profile with current GPU settings after confirmation, and **Rename…** renames the saved file on disk.

Profile names have 1–64 characters. Use lowercase letters, digits, hyphens and underscores, starting with a letter or digit. Reserved device names are rejected. The default directory is `${XDG_CONFIG_HOME:-$HOME/.config}/cmp-voltage/profiles` on Linux and `%LOCALAPPDATA%\cmp-voltage\profiles` on Windows. **Delete…** asks for confirmation before removing the selected file. **Refresh** reloads the list from disk.

```sh
./cmp-ctl -i 0 profile save quiet-gaming
./cmp-ctl -i 0 profile save quiet-gaming --overwrite --clock-max 1500
./cmp-ctl profile list
./cmp-ctl -i 0 profile show quiet-gaming
sudo ./cmp-ctl -i 0 profile --directory "${XDG_CONFIG_HOME:-$HOME/.config}/cmp-voltage/profiles" apply quiet-gaming
./cmp-ctl profile rename quiet-gaming silent-gaming
./cmp-ctl profile delete silent-gaming
```

Use `--directory` when elevating into a different account so the CLI can find the original user's profiles. On Windows, use `.\cmp-ctl.exe -i 0 profile apply quiet-gaming` in an administrator PowerShell. Choose one GPU with `-i` for profile capture, preview and apply. `profile list`, `profile rename` and `profile delete` operate on the saved files and require no GPU.

## Apply a named profile at startup

Select the card and a saved profile in the GUI. Click **Set startup profile…**, review the preview and approve the administrator prompt.

- On Linux, the systemd service `cmp-voltage-startup.service` applies the copy at boot and after resume from suspend or hibernation (`suspend.target`, `hibernate.target`, `hybrid-sleep.target`, `suspend-then-hibernate.target`). Check its output with `journalctl -b -u cmp-voltage-startup.service`. If you use an INI service on the same card, disable that service before setting a named startup profile.
- On Windows, Task Scheduler runs the copy at sign-in and after resume from sleep (`Microsoft-Windows-Power-Troubleshooter`, Event ID 1) under the same administrator account that confirmed UAC. The task name starts with `CMP Voltage Startup`. The desktop GUI can stay closed on both systems.

Linux stores one system-wide configuration; Windows stores one configuration per account. Multiple cards can each have their own installed startup profile, keyed by PCI address, so the driver can assign different indices at the next boot. Existing single-card startup files remain supported. The helper waits for the configured cards and driver interfaces to become ready. Run **Set startup profile…** again to replace a card's installed copy or update the startup helper after a new build.

**Disable for GPU…** removes the installed profile for the selected card only. **Disable startup…** (or **Disable all startup…** when several cards are configured) removes every installed startup profile and disables the startup task or service. Use **Restore defaults…** to reset the card immediately. Deleting a saved named profile leaves its installed startup copy active until you disable startup.

## INI presets and reset

The bundled presets live in `profiles.conf`. Linux reads `/etc/cmp-tune.conf`. On Windows, the GUI and CLI look beside the executable. The binaries use the bundled presets when their configuration files are absent. The CLI accepts `--config FILE` before the subcommand to load a different INI file.

| Key | Unit | Setting |
| --- | --- | --- |
| `power_w` | W | Board power limit |
| `core_offset` | MHz | Global core offset |
| `mem_offset` | MHz | Global memory offset |
| `clock_min` | MHz | Lower graphics clock bound |
| `clock_max` | MHz | Upper graphics clock bound |

The bundled `efficient` and `quiet` presets request 150 W / 1650 MHz and 130 W / 1500 MHz respectively. They preserve unspecified offsets. If only one clock bound is set, the driver-reported limit supplies the other. A nonempty preset with no clock bounds releases a previous NVML graphics clock lock where supported.

```sh
./cmp-ctl list
./cmp-ctl -i 0 show efficient
sudo ./cmp-ctl -i 0 apply efficient
sudo ./cmp-ctl -i 0 set --power-w 150 --core-offset -15
sudo ./cmp-ctl -i 0 reset
```

Commands that support multiple matching cards use all of them when `-i` is omitted. `--expect-pci`, used with `-i`, rejects a device whose PCI address differs. Targeted write failures report driver errors and any rollback failures. For an INI operation across several cards, a later failure can leave changes applied to cards that already completed. NVML clock bounds are written last because this backend cannot read the previous bounds back.

`stock`, `reset` and **Restore defaults…** restore the factory power limit, clear supported global and per-point offsets, and release the NVML and V/F locks. Disable a configured startup profile to stop it being reapplied on the next boot or sign-in.

### Optional Linux INI boot service

From the root of an extracted Linux release archive, install the CLI, example configuration and units.

```sh
sudo install -m 0755 cmp-ctl /usr/local/bin/cmp-ctl
sudo install -m 0644 packaging/systemd/cmp-tune-profile.service packaging/systemd/cmp-tune-boot@.service /etc/systemd/system/
sudo systemctl daemon-reload
```

For a source build, install `target/release/cmp-ctl`. To customize the presets, copy the example `profiles.conf` (`config/profiles.conf` in a source checkout) to `/etc/cmp-tune.conf` and edit it.

The all-card service is `cmp-tune-profile.service`. An instance such as `cmp-tune-boot@0.service` applies a preset to one NVML index. Check indices after changing hardware. Both units default to `efficient`. To select a different preset for GPU 0, run `sudo systemctl edit cmp-tune-boot@0.service` and add the override below.

```ini
[Service]
Environment=CMP_PROFILE=quiet
```

Enable the chosen unit with `sudo systemctl enable cmp-tune-boot@0.service` or `sudo systemctl enable cmp-tune-profile.service`. Disable the same unit to stop applying it at boot.
