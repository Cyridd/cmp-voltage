# SPDX-License-Identifier: GPL-3.0-or-later
"""Linux CMP 40HX hardware test. The default run only measures the current settings.
Use --edit for curve editing and restoration, or --edge-test to test which voltage
the card uses when adjacent rows share one frequency. Run as a normal user
with a current sudo ticket. Only the application's writer processes use sudo.
"""
import argparse
from collections import Counter
import csv
import ctypes as ct
import ctypes.util
import json
import os
from pathlib import Path
import signal
import statistics
import subprocess
import time
from contextlib import ExitStack
from decimal import Decimal

BIN = Path(__file__).resolve().parents[2] / "target" / "release"
N = 3072


def run(args):
    child = subprocess.run(args, capture_output=True, text=True, timeout=45)
    if child.returncode:
        raise RuntimeError(child.stderr.strip() or f"Command failed with status {child.returncode}")
    return child.stdout.strip()


def bind(lib, name, *args):
    func = getattr(lib, name)
    func.argtypes = args
    func.restype = ct.c_int

    def checked(*values):
        code = func(*values)
        if code:
            raise RuntimeError(f"{name} returned {code}")
    return checked


def library(name):
    soname = ct.util.find_library(name) or f"lib{name}.so"
    return ct.CDLL(soname)


class Load:
    def __init__(self, pci, cleanup):
        cuda, blas = library("cudart"), library("cublas")
        ptr, integer, size = ct.c_void_p, ct.c_int, ct.c_size_t
        gpu = integer()
        domain, address = pci.split(":", 1)
        bus = f"{int(domain, 16):04x}:{address}".encode("ascii")
        bind(cuda, "cudaDeviceGetByPCIBusId", ct.POINTER(integer), ct.c_char_p)(ct.byref(gpu), bus)
        bind(cuda, "cudaSetDevice", integer)(gpu)
        self.handle = ptr()
        bind(blas, "cublasCreate_v2", ct.POINTER(ptr))(ct.byref(self.handle))
        cleanup.callback(bind(blas, "cublasDestroy_v2", ptr), self.handle)
        self.buffers = []
        alloc = bind(cuda, "cudaMalloc", ct.POINTER(ptr), size)
        fill = bind(cuda, "cudaMemset", ptr, integer, size)
        free = bind(cuda, "cudaFree", ptr)
        for _ in range(3):
            buf = ptr()
            alloc(ct.byref(buf), N*N*4)
            cleanup.callback(free, buf)
            fill(buf, 0x3f, N*N*4)
            self.buffers.append(buf)
        self.sync = bind(cuda, "cudaDeviceSynchronize")
        self.copy = bind(cuda, "cudaMemcpy", ptr, ptr, size, integer)
        fp = ct.POINTER(ct.c_float)
        self.gemm = bind(blas, "cublasSgemm_v2", ptr, integer, integer, integer, integer, integer,
                         fp, ptr, integer, ptr, integer, fp, ptr, integer)
        self.one, self.zero = ct.c_float(1), ct.c_float(0)

    def batch(self):
        a, b, c = self.buffers
        for _ in range(4):
            self.gemm(self.handle, 0, 0, N, N, N, ct.byref(self.one), a, N, b, N,
                      ct.byref(self.zero), c, N)
        self.sync()
        return 4

    def warm(self, seconds):
        end = time.monotonic() + seconds
        while time.monotonic() < end:
            self.batch()

    def check(self):
        value = ct.c_float()
        scalar = ct.c_float.from_buffer_copy(bytes([0x3f])*4).value
        for index in (0, N*N//2, N*N-1):
            self.copy(ct.byref(value), self.buffers[2].value+4*index, 4, 2)
            if not abs(value.value - N*scalar**2) < 0.001*N*scalar**2:
                raise RuntimeError("Incorrect SGEMM output")


def dump(path, value):
    path.write_text(json.dumps(value, indent=2) + "\n", encoding="utf-8")


def lock_arg(lock):
    if lock == "auto":
        return "auto"
    return format(Decimal(lock["manual"]) / 1000, "f")


def offsets(curve):
    return [(p["slot"], p["voltage_uv"], p["delta_khz"]) for p in curve]


def controls(card):
    return {k: card[k] for k in ("limit_mw", "core_offset", "mem_offset", "vf_lock")}


# Both shapes keep the right end at 731.25 mV and the frequency at 1350 MHz.
EDGE_KHZ = 1350000
EDGE_BINS = (718750, 725000, 731250)
EDGE_CASES = (
    ("narrow_725", 725000, 725000),
    ("wide_725", 718750, 725000),
    ("wide_731", 718750, 731250),
    ("narrow_731", 725000, 731250),
    ("narrow_725_repeat", 725000, 725000),
    ("wide_725_repeat", 718750, 725000),
)


def edge_edits(curve, original_delta, edge):
    rows = {p["voltage_uv"]: p for p in curve}
    if not all(uv in rows and uv in original_delta for uv in EDGE_BINS):
        raise ValueError("This experiment requires the 718.75, 725 and 731.25 mV rows")
    edits = []
    for uv in EDGE_BINS:
        before = rows[uv]
        target = EDGE_KHZ - 15000 if uv < edge else EDGE_KHZ
        original_khz = before["clock_khz"] - before["delta_khz"] + original_delta[uv]
        if target > original_khz:
            raise ValueError(f"Test would exceed the starting offset at {uv/1000:g} mV")
        if before["clock_khz"] != target:
            edits.append({"before": before, "target_khz": target})
    return edits


def verify_curve_readback(before, edits, observed):
    """Verify the voltage grid, every programmed offset and each requested frequency."""
    if len(before) != len(observed):
        raise RuntimeError(f"Curve length changed from {len(before)} to {len(observed)}")
    targets = {e["before"]["slot"]: e["target_khz"] for e in edits}
    drift = []
    for old, new in zip(before, observed):
        slot = old["slot"]
        target = targets.get(slot)
        expected_delta = old["delta_khz"]
        if target is not None:
            expected_delta += target - old["clock_khz"]
        for field, expected in (("slot", slot), ("voltage_uv", old["voltage_uv"]),
                                ("delta_khz", expected_delta)):
            if new[field] != expected:
                raise RuntimeError(f"Slot {slot}: expected {field}={expected}, read {new[field]}")
        if target is not None and new["clock_khz"] != target:
            raise RuntimeError(f"Slot {slot}: requested {target} kHz, read {new['clock_khz']} kHz")
        if target is None and old["clock_khz"] != new["clock_khz"]:
            drift.append(slot)
    return drift


class Experiment:
    def __init__(self, args):
        self.args = args
        self.cli = [str(BIN / "cmp-ctl"), "-i", str(args.index)]
        card = self.status()
        self.pci = card["pci"]
        self.cli += ["--expect-pci", self.pci]
        self.original = controls(card)
        self.original_lock = lock_arg(self.original["vf_lock"])
        self.initial = self.curve()
        self.point(self.initial)
        self.out = args.output
        self.out.mkdir(parents=True, exist_ok=False)
        self.backup = self.out / "before.json"
        dump(self.backup, self.initial)
        dump(self.out/"settings-before.json", self.original)

    def status(self):
        return json.loads(run([*self.cli, "status", "--json"]))[0]

    def curve(self):
        return json.loads(run([*self.cli, "vf-points", "--json"]))

    def point(self, curve):
        matches = [p for p in curve if p["voltage_uv"] == self.args.uv]
        if len(matches) != 1:
            raise ValueError("Voltage does not select exactly one graphics row")
        return matches[0]

    def lock(self, value):
        if lock_arg(self.status()["vf_lock"]) != value:
            print(run(["sudo", "-n", *self.cli, "vf-lock", value]), flush=True)

    def apply_original(self):
        if offsets(self.curve()) != offsets(self.initial):
            print(run(["sudo", "-n", *self.cli, "curve-apply", str(self.backup)]), flush=True)

    def edit(self, plateau):
        curve = self.curve()
        anchor = self.point(curve)
        edits = []
        for point in curve:
            if plateau and point["voltage_uv"] >= anchor["voltage_uv"]:
                target = anchor["clock_khz"]
            elif not plateau and point == anchor:
                target = point["clock_khz"] - 15000
            else:
                continue
            if target > point["clock_khz"] or target <= 0:
                raise ValueError("This curve would require raising a point during the test")
            if target != point["clock_khz"]:
                edits.append({"before":point, "target_khz":target})
        if not edits:
            raise ValueError("The test would not change any points")
        self.write_edits(curve, edits, "plateau" if plateau else "single_point")

    def write_edits(self, curve, edits, phase):
        evidence = {"before": curve, "edits": edits}
        path = self.out / f"{phase}-write.json"
        dump(path, evidence)
        request = {"index": self.args.index, "pci": self.pci, "edits": edits}
        print(run(["sudo", "-n", str(BIN / "cmp-voltage"), "--write",
                   json.dumps(request, separators=(",", ":"))]), flush=True)
        observed = self.curve()
        evidence["observed_after"] = observed
        dump(path, evidence)
        drift = verify_curve_readback(curve, edits, observed)
        if drift:
            print(f"Effective frequencies changed at {len(drift)} unedited slots; "
                  "their offsets are unchanged.", flush=True)

    def phase(self, name, load=None, observe=None):
        print(f"Sampling {name}", flush=True)
        dump(self.out/(name+"-curve.json"), self.curve())
        if load:
            load.warm(3)
        start_state = observe() if observe else None
        clock = time.monotonic()
        operations = 0
        dest = self.out/(name+".csv")
        with dest.open("x", encoding="utf-8") as output:
            with subprocess.Popen([*self.cli, "status", "--csv", "--samples", str(self.args.samples),
                                   "--interval-ms", "250"], stdout=output, stderr=subprocess.PIPE,
                                  text=True) as monitor:
                try:
                    while monitor.poll() is None:
                        if time.monotonic()-clock > self.args.samples*0.5 + 30:
                            raise RuntimeError("Telemetry timeout")
                        if load:
                            operations += load.batch()
                        else:
                            time.sleep(.05)
                finally:
                    if monitor.poll() is None:
                        monitor.terminate()
                if monitor.wait(timeout=10):
                    raise RuntimeError(monitor.stderr.read().strip() or "Telemetry failed")
        elapsed = time.monotonic()-clock
        end_state = observe() if observe else None
        if load:
            load.check()
        with dest.open(encoding="utf-8") as fp:
            rows = list(csv.DictReader(fp))
        if len(rows) != self.args.samples or any(int(r["gpu_index"]) != self.args.index for r in rows):
            raise RuntimeError("Incomplete telemetry")
        times = [int(r["unix_ms"]) for r in rows]
        if any(a>=b for a,b in zip(times,times[1:])):
            raise RuntimeError("Sample time did not increase")
        stats = {"samples":len(rows),"p0":sum(r["pstate"]=="0" for r in rows)}
        for key in ("core_mhz","voltage_mv","power_w","temperature_c","power_limit_w"):
            vals = [float(r[key]) for r in rows]
            stats[key] = {"min":min(vals),"median":statistics.median(vals),
                          "mean":statistics.mean(vals),"max":max(vals)}
        if load:
            stats["sgemm_gflops"] = operations * (2*N**3)/1e9/elapsed
        if observe:
            pairs = Counter((r["pstate"], r["voltage_mv"], r["core_mhz"]) for r in rows)
            stats["pairs"] = [
                {"pstate": int(state), "voltage_uv": int(Decimal(mv)*1000),
                 "clock_khz": int(Decimal(mhz)*1000), "samples": count}
                for (state, mv, mhz), count in pairs.most_common()
            ]
            stats["start_state"] = start_state
            stats["end_state"] = end_state
        return stats

    def edge_state(self):
        curve = self.curve()
        return {"controls": controls(self.status()),
                "bins_at_1350_uv": [p["voltage_uv"] for p in curve if p["clock_khz"] == EDGE_KHZ],
                "local_rows": [p for p in curve if 712500 <= p["voltage_uv"] <= 737500]}

    def edge_test(self, load, stats):
        original_delta = {p["voltage_uv"]: p["delta_khz"] for p in self.initial}
        previous_edge = None
        programmed_offsets = None
        for phase, edge, requested in EDGE_CASES:
            # Change one factor at a time. A lock change uses the existing curve.
            self.lock(format(Decimal(requested)/1000, "f"))
            curve = self.curve()
            if programmed_offsets is not None and offsets(curve) != programmed_offsets:
                raise RuntimeError("Programmed offsets changed between phases")
            if edge != previous_edge:
                edits = edge_edits(curve, original_delta, edge)
                if edits:
                    self.write_edits(curve, edits, phase)
                programmed_offsets = offsets(self.curve())
                previous_edge = edge
            expected_controls = {**self.original, "vf_lock": {"manual": requested}}
            expected_bins = [uv for uv in EDGE_BINS if uv >= edge]
            result = self.phase(phase, load, self.edge_state)
            result["predicted_voltage_uv"] = edge
            result["requested_lock_uv"] = requested
            result["conditions_verified"] = all(
                state["controls"] == expected_controls and state["bins_at_1350_uv"] == expected_bins
                for state in (result["start_state"], result["end_state"])
            )
            result["matching_samples"] = sum(
                pair["samples"] for pair in result["pairs"]
                if (pair["pstate"], pair["voltage_uv"], pair["clock_khz"]) == (0, edge, EDGE_KHZ)
            )
            stats[phase] = result
            print(f"{phase}: predicted {edge/1000:g} mV, {result['matching_samples']}/"
                  f"{result['samples']} samples at that voltage and 1350 MHz; "
                  f"curve and lock verified: {result['conditions_verified']}", flush=True)

    def execute(self):
        stats = {}
        try:
            stats["idle_before"] = self.phase("idle_before")
            with ExitStack() as cleanup:
                load = Load(self.pci, cleanup)
                if self.args.edge_test:
                    self.lock("725")
                load.warm(5)
                if self.args.edge_test:
                    self.edge_test(load, stats)
                else:
                    if self.args.edit:
                        self.lock("auto")
                    stats["boost_before"] = self.phase("boost_before", load)
                    if self.args.edit:
                        self.lock(format(Decimal(self.args.uv)/1000,"f"))
                        stats["locked_a"] = self.phase("locked_a", load)
                        self.edit(plateau=False)
                        stats["locked_b"] = self.phase("locked_b", load)
                        self.apply_original()
                        stats["locked_a2"] = self.phase("locked_a2", load)
                        self.lock("auto")
                        self.edit(plateau=True)
                        stats["flat_auto"] = self.phase("flat_auto", load)
                        self.apply_original()
                        stats["boost_after"] = self.phase("boost_after", load)
        finally:
            try:
                dump(self.out/"summary.json", stats)
            finally:
                self.restore_and_verify()
        time.sleep(4)
        stats["idle_after"] = self.phase("idle_after")
        dump(self.out/"summary.json", stats)
        print(f"Finished. Restored controls and per-point offsets verified. Results: {self.out}", flush=True)

    def restore_and_verify(self):
        if self.args.edit or self.args.edge_test:
            try:
                self.apply_original()
            finally:
                self.lock(self.original_lock)
        final_curve = self.curve()
        final_controls = controls(self.status())
        dump(self.out/"after.json", final_curve)
        dump(self.out/"settings-after.json", final_controls)
        if offsets(self.initial) != offsets(final_curve) or final_controls != self.original:
            raise RuntimeError("Restoration check failed")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--index", type=int, default=0)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--edit", action="store_true")
    mode.add_argument("--edge-test", action="store_true",
                      help="Compare two lower edges and two requested locks at a fixed 1350 MHz")
    parser.add_argument("--samples", type=int, default=40)
    parser.add_argument("--voltage-mv", type=Decimal, default=Decimal("725"))
    parser.add_argument("--output", type=Path, required=True, help="New directory for CSV and curve snapshots")
    args = parser.parse_args()
    uv = args.voltage_mv*1000
    if not uv.is_finite() or uv != uv.to_integral_value() or uv <= 0 or not 2 <= args.samples <= 2400:
        parser.error("Use a positive voltage in whole microvolts and 2 to 2400 samples")
    args.uv = int(uv)
    if os.geteuid() == 0:
        parser.error("Run the test as your normal user")
    if args.edge_test and args.uv != 725000:
        parser.error("--edge-test uses the fixed 725 and 731.25 mV locks")
    if args.edit or args.edge_test:
        run(["sudo","-n","true"])
    def interrupted(signum, frame):
        raise KeyboardInterrupt
    signal.signal(signal.SIGTERM, interrupted)
    Experiment(args).execute()


if __name__ == "__main__":
    main()
