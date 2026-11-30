# Driver support and hardware validation

## Driver interfaces

The application detects the CMP 40HX through NVML. It matches the NVAPI device by UUID, with a unique PCI match when UUID matching is unavailable. Linux loads `libnvidia-ml.so.1` and `libnvidia-api.so.1`. The current-voltage query can run without a desktop session. If NVAPI cannot provide voltage and a display is available, Linux tries the NVIDIA Settings `GPUCurrentCoreVoltage` attribute. The probe and GUI report missing driver interfaces.

On Windows, the app loads `nvapi64.dll` and checks System32 for `nvml.dll`. It also checks the NVIDIA NVSMI directory under Program Files for older driver installations. Use `cmp-ctl.exe probe` in PowerShell to see which interfaces the installed driver reports.

Voltage is a driver reading, converted from µV to mV. The illustrative tests below used driver telemetry without an independent electrical measurement. Compare the same workload and clock when assessing power or undervolt stability. The current-voltage query and V/F lock use private NVAPI interfaces. [Voltage ABI reference](https://github.com/falahati/NvAPIWrapper/blob/2a41eb4d6b1bceff5dbb33a3b5ea70bd582214a7/NvAPIWrapper/Native/GPU/Structures/PrivateVoltageStatusV1.cs) · [Lock ABI reference](https://github.com/falahati/NvAPIWrapper/blob/2a41eb4d6b1bceff5dbb33a3b5ea70bd582214a7/NvAPIWrapper/Native/GPU/Structures/PrivateClockBoostLockV2.cs)

## Manual feature checks

Manual checks on Linux and Windows confirmed named-profile deletion and automatic profile application at boot and sign-in. The Windows curve-trial flow was also confirmed, including the timer, rollback and **Keep**.

Earlier Windows checks confirmed individual writes for the power limit and global offsets, and confirmed **Restore defaults**. A CLI test with driver 621.01 applied a +15 MHz global core offset and restored it to zero. NVML reported a 147.2 W power limit after each write. An explicit NVML clock range on Windows remains unverified. Earlier desktop runs recorded approximately 120 MB RAM on Windows and 75 MB on Linux.

## Linux measurements

The reference 40HX with driver 620.70.06 reported a 184 W factory limit and a 110–220 W range. NVML read back 149 W, −15 MHz core and −100 MHz memory after a tuning write.

At idle, NVAPI reported 643.75 mV at 300 MHz in P8. During a five-second cuBLAS SGEMM run at a 150 W power limit and zero offsets, 26 P0 samples ranged from 925 to 943.75 mV. Back at 300 MHz in P8, the driver reported 637.5 mV.

In a separate pair of four-second 3072 × 3072 cuBLAS SGEMM runs at 150 W and zero offsets, stock boost ranged from 1785 to 1920 MHz. With a 300–1500 MHz NVML lock, all 254 samples after the first 1.5 seconds read 1500 MHz.

### V/F lock and plateau

NVAPI exposed a 725 mV / 1365 MHz point. Selecting it through `SetClockBoostLock` required administrator privileges. With the lock active, idle stayed at 643.75 mV in P8 at 300 MHz. During a separate Linux run with a 1350 MHz plateau and the lock set to 731.25 mV, the driver reported 718.75 mV under load.

The same 3072 × 3072 cuBLAS SGEMM workload was measured with a 150 W power limit and zero offsets. Each phase used 22 P0 samples after a 1.2-second settling period.

| Graphics mode | Voltage (mV) | Core clock (MHz) | Mean board power (W) |
| --- | ---: | ---: | ---: |
| Automatic | 912.5–931.25 | 1770–1800 | 149.15 |
| 725 mV point | 725 | 1365 | 92.59 |
| Automatic after release | 906.25–925 | 1755–1800 | 149.54 |

All 22 locked samples were at 725 mV and 1365 MHz. The measured power fell along with the core clock. The card returned to P8 at 300 MHz after the workload ended. Long-term stability, energy savings at equal throughput, and a signed voltage offset for the whole curve remain unverified.

The separate `curve-test 725` diagnostic changed slot 44 from 1365 to 1350 MHz and restored it to 1365 MHz. The tool compared the graphics rows and boost table after each write.

## Windows measurements

With driver 621.01, idle voltage was 643.75 mV in P8. A FurMark Vulkan run at 1600 × 900 used an 80% power limit (147.2 W) and zero global offsets. All ten samples were in P0. NVAPI reported 725 mV four times and 731.25 mV six times.

A separate under-load test compared a 725 mV V/F lock with Auto. The driver reported the selected mode in all ten samples of each run. Both stayed in P0 with a 147.2 W limit, a 7000 MHz memory clock, and zero offsets.

| Mode | Voltage (mV) | Core clock (MHz) | Mean board power (W) |
| --- | ---: | ---: | ---: |
| 725 mV point | 725 | 1365 in 9 samples, 1350 in 1 | 141.88 |
| Auto | 712.5–725 | 1320–1350 | 143.19 |

## Repeat the Linux curve experiment

From a source checkout, build the release GUI and CLI as described in [Build and release](build.md). Run the experiment as a normal user and supply a new directory for results.

```sh
python3 -B tools/curve-lab/curve_load_experiment.py --index 0 --output /path/to/new-directory
```

The default run measures the current tuning settings. Optional `--edit` and `--edge-test` runs write and verify curve changes, then restore the starting offsets and lock. They require an existing sudo authorization (`sudo -v`) and a GPU that exposes the required points. The output includes CSV telemetry and curve snapshots for the observed phases.
