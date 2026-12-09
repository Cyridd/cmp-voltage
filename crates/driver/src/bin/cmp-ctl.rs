// SPDX-License-Identifier: GPL-3.0-or-later
use clap::{Args, Parser, Subcommand};
use cmp_driver::{
    Monitor, NamedProfile, Operation, Settings, Target, VfLock, apply_named_profile,
    delete_named_profile, load_named_profile, named_profile_dir, named_profiles, profile_gpu,
    rename_named_profile, save_named_profile, save_named_profile_overwrite,
};
use std::{path::PathBuf, process::ExitCode, thread, time::Duration};

#[derive(Parser)]
#[command(about = "Monitor and tune NVIDIA CMP HX cards")]
struct Cli {
    #[arg(short = 'i', long)]
    index: Option<u32>,
    #[arg(long, requires = "index")]
    expect_pci: Option<String>,
    #[arg(long)]
    config: Option<PathBuf>,
    #[command(subcommand)]
    action: Action,
}
#[derive(Subcommand)]
enum Action {
    /// Check installed driver, GPU identity, NVAPI interfaces, and telemetry without changing settings.
    Probe {
        /// Print structured diagnostic report as JSON.
        #[arg(long)]
        json: bool,
        /// Include all detected NVIDIA GPUs (read-only diagnostic).
        #[arg(long)]
        all: bool,
    },
    /// List the graphics voltage/frequency points reported by NVAPI.
    VfPoints {
        /// Print the V3 graphics rows and current boost-table deltas for one GPU.
        #[arg(long)]
        json: bool,
    },
    /// Temporarily lower one curve point by 15 MHz, verify all rows and restore.
    CurveTest {
        voltage: VfLock,
    },
    /// Set the frequency of one graphics curve point, in MHz.
    CurveSet {
        voltage: VfLock,
        mhz: u32,
    },
    /// Apply per-point offsets from a vf-points --json snapshot.
    CurveApply {
        file: PathBuf,
    },
    /// Select an exact point in mV (e.g. 718.75), or restore auto boost.
    VfLock {
        point: VfLock,
    },
    List {
        #[arg(long)]
        json: bool,
    },
    Status {
        /// Write timestamped voltage, clock, power and temperature samples.
        #[arg(long, conflicts_with = "json")]
        csv: bool,
        #[arg(long)]
        json: bool,
        #[arg(long,default_value_t=1,value_parser=clap::value_parser!(u32).range(1..))]
        samples: u32,
        #[arg(long,default_value_t=1000,value_parser=clap::value_parser!(u64).range(1..))]
        interval_ms: u64,
    },
    /// Save, preview or apply a complete GPU snapshot.
    Profile {
        /// Override the per-user directory (useful when applying as root).
        #[arg(long, global = true)]
        directory: Option<PathBuf>,
        #[command(subcommand)]
        action: ProfileAction,
    },
    Show {
        #[arg(default_value = "stock")]
        profile: String,
    },
    Apply {
        profile: String,
    },
    Set(Edits),
    Reset,
    CoreOffset {
        #[arg(allow_hyphen_values = true)]
        mhz: i32,
    },
}
#[derive(Subcommand)]
enum ProfileAction {
    List,
    Save {
        name: String,
        /// Replace an existing profile of the same name.
        #[arg(long)]
        overwrite: bool,
        /// Optional lower graphics clock bound in MHz (saves profile v2).
        #[arg(long)]
        clock_min: Option<i32>,
        /// Optional upper graphics clock bound in MHz (saves profile v2).
        #[arg(long)]
        clock_max: Option<i32>,
    },
    Show {
        name: String,
    },
    Apply {
        name: String,
    },
    /// Rename a saved profile on disk.
    Rename {
        old_name: String,
        new_name: String,
    },
    /// Delete a saved profile by name.
    Delete {
        name: String,
    },
}

#[derive(Args)]
struct Edits {
    #[arg(long)]
    power_w: Option<i32>,
    #[arg(long, allow_hyphen_values = true)]
    core_offset: Option<i32>,
    #[arg(long, allow_hyphen_values = true)]
    mem_offset: Option<i32>,
    #[arg(long)]
    clock_min: Option<i32>,
    #[arg(long)]
    clock_max: Option<i32>,
}
fn run(cli: Cli) -> Result<(), String> {
    let target = Target {
        index: cli.index,
        pci: cli.expect_pci.as_deref(),
    };
    let presets = || cmp_driver::profiles(cli.config.as_deref());
    let named = |name: &str| -> Result<Operation, String> {
        let profile = presets()?
            .remove(name)
            .ok_or_else(|| format!("Unknown profile: {name}"))?;
        Ok(if profile == Settings::default() {
            Operation::Reset
        } else {
            Operation::Profile(profile)
        })
    };
    match cli.action {
        Action::VfPoints { json: true } => println!(
            "{}",
            serde_json::to_string(&cmp_driver::curve_points(target)?).map_err(|e| e.to_string())?
        ),
        Action::CurveTest { voltage } => {
            println!("{}", cmp_driver::test_curve_point(target, voltage)?)
        }
        Action::CurveSet { voltage, mhz } => {
            println!("{}", cmp_driver::set_curve_point(target, voltage, mhz)?)
        }
        Action::CurveApply { file } => {
            let saved: Vec<cmp_driver::CurvePoint> =
                serde_json::from_reader(std::fs::File::open(file).map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?;
            println!("{}", cmp_driver::apply_saved_curve(target, &saved)?);
        }
        Action::VfPoints { json: false } => println!("{}", cmp_driver::list_vf_points(target)?),
        Action::VfLock { point } => println!(
            "{}",
            cmp_driver::change(target, Operation::Vf(point, None))?
        ),
        Action::Probe { json: true, all } => println!(
            "{}",
            serde_json::to_string_pretty(&cmp_driver::probe_report(target, all)?)
                .map_err(|e| e.to_string())?
        ),
        Action::Probe { json: false, all } => println!("{}", cmp_driver::probe_text(target, all)?),
        Action::List { json } => {
            let ps = presets()?;
            if json {
                println!("{}", serde_json::to_string(&ps).map_err(|e| e.to_string())?);
            } else {
                for (name, s) in ps {
                    println!(
                        "{name}  {}",
                        serde_json::to_string(&s).map_err(|e| e.to_string())?
                    );
                }
            }
        }
        Action::Status {
            csv,
            json,
            samples,
            interval_ms,
        } => {
            let mut monitor = Monitor::default();
            if csv {
                println!(
                    "unix_ms,gpu_index,pstate,voltage_mv,core_mhz,memory_mhz,power_w,power_limit_w,temperature_c,fan_percent,gpu_util_percent,mem_util_percent,throttle_reasons"
                );
            }
            for i in 0..samples {
                if i > 0 {
                    thread::sleep(Duration::from_millis(interval_ms));
                }
                let mut gpus = monitor.sample()?;
                gpus.retain(|g| target.index.is_none_or(|index| g.index == index));
                if gpus.is_empty() {
                    return Err("No selected CMP HX GPU".into());
                }
                if let Some(pci) = target.pci
                    && !gpus[0].pci.eq_ignore_ascii_case(pci)
                {
                    return Err("Selected GPU address changed".into());
                }
                if csv {
                    let ms = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_err(|e| e.to_string())?
                        .as_millis();
                    for g in gpus {
                        let value = |v: Option<u32>| v.map(|x| x.to_string()).unwrap_or_default();
                        let watts = |v: Option<u32>| {
                            v.map(|x| (f64::from(x) / 1000.0).to_string())
                                .unwrap_or_default()
                        };
                        let throttle = g
                            .throttle_reasons
                            .map(|r| format!("0x{r:x}"))
                            .unwrap_or_default();
                        println!(
                            "{ms},{},{},{},{},{},{},{},{},{},{},{},{}",
                            g.index,
                            value(g.pstate),
                            g.voltage_mv.map(|v| v.to_string()).unwrap_or_default(),
                            value(g.core_mhz),
                            value(g.mem_mhz),
                            watts(g.draw_mw),
                            watts(g.limit_mw),
                            value(g.temperature_c),
                            value(g.fan_percent),
                            value(g.gpu_util_percent),
                            value(g.mem_util_percent),
                            throttle
                        );
                    }
                } else if json {
                    println!(
                        "{}",
                        serde_json::to_string(&gpus).map_err(|e| e.to_string())?
                    );
                } else {
                    for g in gpus {
                        let fmt = |v: Option<u32>, scale: f64| {
                            v.map_or("n/a".into(), |x| format!("{}", f64::from(x) / scale))
                        };
                        let vf = g
                            .vf_lock
                            .map_or_else(|| "unavailable".into(), |l| l.to_string());
                        let throttle = match g.throttle_reasons {
                            None => "n/a".into(),
                            Some(0) => "none".into(),
                            Some(mask) => {
                                let labels = cmp_driver::throttle_reason_labels(mask);
                                if labels.is_empty() {
                                    format!("0x{mask:x}")
                                } else {
                                    labels.join(", ")
                                }
                            }
                        };
                        println!(
                            "GPU {}: NVIDIA {}\n  Core voltage: {} mV ({})\n  P-state: {}\n  Board power: {} W (limit {} W)\n  Temperature / fan: {} C / {}%\n  Utilization (GPU / mem): {}% / {}%\n  Clock limits: {throttle}\n  Core / memory clock: {} / {} MHz\n  Core / memory offset: {} / {} MHz\n  Graphics V/F point: {vf}",
                            g.index,
                            g.model,
                            g.voltage_mv.map_or("n/a".into(), |v| v.to_string()),
                            g.voltage_source,
                            g.pstate
                                .filter(|p| *p < 16)
                                .map_or("n/a".into(), |p| format!("P{p}")),
                            fmt(g.draw_mw, 1000.),
                            fmt(g.limit_mw, 1000.),
                            fmt(g.temperature_c, 1.),
                            fmt(g.fan_percent, 1.),
                            fmt(g.gpu_util_percent, 1.),
                            fmt(g.mem_util_percent, 1.),
                            fmt(g.core_mhz, 1.),
                            fmt(g.mem_mhz, 1.),
                            g.core_offset
                                .map_or("n/a".into(), |o| format!("{:+}", o.current)),
                            g.mem_offset
                                .map_or("n/a".into(), |o| format!("{:+}", o.current))
                        );
                    }
                }
            }
        }
        Action::Profile { directory, action } => {
            let directory = directory.map_or_else(named_profile_dir, Ok)?;
            match action {
                ProfileAction::List => {
                    for name in named_profiles(&directory)? {
                        println!("{name}");
                    }
                }
                ProfileAction::Save {
                    name,
                    overwrite,
                    clock_min,
                    clock_max,
                } => {
                    let profile = NamedProfile::capture_with_clocks(
                        &profile_gpu(target)?,
                        clock_min,
                        clock_max,
                    )?;
                    if overwrite {
                        save_named_profile_overwrite(&directory, &name, &profile)?;
                    } else {
                        save_named_profile(&directory, &name, &profile)?;
                    }
                    println!("Saved profile {name}.");
                }
                ProfileAction::Show { name } => {
                    let profile = load_named_profile(&directory, &name)?;
                    println!("{}", profile.preview(&profile_gpu(target)?)?);
                }
                ProfileAction::Apply { name } => {
                    let profile = load_named_profile(&directory, &name)?;
                    println!("{}", apply_named_profile(target, &profile)?);
                }
                ProfileAction::Rename { old_name, new_name } => {
                    rename_named_profile(&directory, &old_name, &new_name)?;
                    println!("Renamed profile {old_name} to {new_name}.");
                }
                ProfileAction::Delete { name } => {
                    delete_named_profile(&directory, &name)?;
                    println!("Deleted profile {name}.");
                }
            }
        }
        Action::Show { profile } => {
            println!("{}", cmp_driver::description(target, named(&profile)?)?)
        }
        Action::Apply { profile } => {
            println!("{}", cmp_driver::change(target, named(&profile)?)?)
        }
        Action::CoreOffset { mhz } => {
            println!("{}", cmp_driver::change(target, Operation::Core(mhz))?)
        }
        Action::Reset => println!("{}", cmp_driver::change(target, Operation::Reset)?),
        Action::Set(e) => println!(
            "{}",
            cmp_driver::change(
                target,
                Operation::Profile(Settings::from_values([
                    e.power_w,
                    e.core_offset,
                    e.mem_offset,
                    e.clock_min,
                    e.clock_max
                ]))
            )?
        ),
    }
    Ok(())
}
fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("cmp-ctl: {e}");
            ExitCode::FAILURE
        }
    }
}
