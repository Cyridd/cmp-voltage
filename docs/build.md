# Build and release

## Source build

Use Rust 1.88 or later and Cargo. egui and the locked image crate require Rust 1.88. The GUI uses egui with OpenGL and runs on Wayland or X11 on Linux. The project builds without a GPU. Hardware operations load the installed NVIDIA driver libraries at runtime.

On Ubuntu, install the libraries used by the GitHub Actions build.

```sh
sudo apt-get install pkg-config libegl-dev libgl-dev libwayland-dev libx11-dev \
  libxcursor-dev libxi-dev libxkbcommon-dev libxrandr-dev
```

On Windows x64, use the Rust MSVC toolchain and a Visual Studio C++ build environment. Run the build from the repository root on either platform.

```sh
cargo build --workspace --locked --release
```

The binaries are `target/release/cmp-voltage` and `target/release/cmp-ctl`, with `.exe` on Windows. Build only the CLI with `cargo build -p cmp-driver --bin cmp-ctl --locked --release`.

With MinGW-w64 installed, Linux can cross-build both Windows x64 binaries.

```sh
rustup target add x86_64-pc-windows-gnu
cargo build --workspace --locked --release --target x86_64-pc-windows-gnu
```

The Windows GNU output goes to `target/x86_64-pc-windows-gnu/release`. The GitHub Actions Windows build uses MSVC.

## Checks

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
python3 -B -m unittest discover -s tools/curve-lab -v
```

The Rust tests cover driver-independent behavior, including a loopback TCP test for the GUI's Windows helper transport. The Python tests cover curve calculations. The separate `tools/curve-lab/curve_load_experiment.py` script runs a hardware experiment and requires the NVIDIA CUDA runtime and cuBLAS libraries. See [hardware validation](hardware.md) for how to use it.

## Project layout

| Path | Contents |
| --- | --- |
| `crates/gui/` | Desktop app, authorized write helper and startup registration |
| `crates/driver/` | NVML and NVAPI access, tuning, profile storage and `cmp-ctl` |
| `config/profiles.conf` | Bundled INI presets |
| `packaging/systemd/` | Linux units for the GUI startup helper and optional INI services |
| `tools/curve-lab/` | Linux curve experiment and its calculation tests |

## GitHub Actions

The **CI** workflow runs for branch pushes and pull requests. It checks formatting and Clippy on stable Rust, then runs the Rust test suite on 1.88.0 on Linux and Windows. Both jobs cache Cargo dependencies and build output. The Linux job also runs the Python tests.

After pushing the source to the default branch, use **Build and release → Run workflow** in Actions, or run `gh workflow run release.yml`. The workflow tests and builds on Ubuntu 24.04 and Windows x64. It uploads a `.tar.gz` archive for Linux and a `.zip` archive for Windows. Each includes the GUI, CLI, example INI configuration, documentation and license. The Linux archive also includes the optional INI boot units.

Pushing a tag that starts with `v` publishes both archives and `SHA256SUM` to that tag's GitHub Release. To verify both downloads on Linux, save all three files in the same directory and run `sha256sum -c SHA256SUM`. A manual workflow run produces downloadable Actions artifacts.
