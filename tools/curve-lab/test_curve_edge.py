# SPDX-License-Identifier: GPL-3.0-or-later
from copy import deepcopy
import unittest

from curve_load_experiment import EDGE_BINS, EDGE_CASES, EDGE_KHZ, edge_edits, verify_curve_readback


class CurveEdgeTests(unittest.TestCase):
    def setUp(self):
        self.curve = [
            {"slot": slot, "voltage_uv": 718750 + (slot - 43) * 6250,
             "clock_khz": 1350000 + (slot - 43) * 15000, "delta_khz": 0}
            for slot in range(42, 47)
        ]
        self.original = {p["voltage_uv"]: p["delta_khz"] for p in self.curve}

    @staticmethod
    def apply(curve, edits):
        result = deepcopy(curve)
        for e in edits:
            p = next(p for p in result if p["slot"] == e["before"]["slot"])
            p["delta_khz"] += e["target_khz"] - p["clock_khz"]
            p["clock_khz"] = e["target_khz"]
        return result

    def test_plateau_moves_without_changing_frequency_or_exceeding_opening_offsets(self):
        curve = self.curve
        for name, edge, lock in EDGE_CASES:
            with self.subTest(name=name):
                edits = edge_edits(curve, self.original, edge)
                observed = self.apply(curve, edits)
                self.assertEqual(verify_curve_readback(curve, edits, observed), [])
                curve = observed
                bins = [p["voltage_uv"] for p in curve if p["clock_khz"] == EDGE_KHZ]
                self.assertEqual(bins, [uv for uv in EDGE_BINS if uv >= edge])
                self.assertIn(lock, bins)
                self.assertTrue(all(p["delta_khz"] <= self.original[p["voltage_uv"]] for p in curve))

    def test_only_unedited_effective_clock_drift_is_accepted(self):
        edits = edge_edits(self.curve, self.original, 725000)
        observed = self.apply(self.curve, edits)
        observed[0]["clock_khz"] -= 15000
        self.assertEqual(verify_curve_readback(self.curve, edits, observed), [42])
        for index, field in [(0, "slot"), (0, "voltage_uv"), (0, "delta_khz"),
                             (2, "clock_khz"), (2, "delta_khz")]:
            with self.subTest(index=index, field=field):
                bad = deepcopy(observed)
                bad[index][field] += 1
                with self.assertRaises(RuntimeError):
                    verify_curve_readback(self.curve, edits, bad)
        with self.assertRaises(RuntimeError):
            verify_curve_readback(self.curve, edits, observed[:-1])

    def test_rejects_a_plateau_requiring_an_increased_starting_offset(self):
        self.curve[1]["clock_khz"] = EDGE_KHZ - 15000
        with self.assertRaises(ValueError):
            edge_edits(self.curve, self.original, 718750)


if __name__ == "__main__":
    unittest.main()
