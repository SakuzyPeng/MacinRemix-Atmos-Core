import unittest

from qc_summary import extract_summary, render_text


class SummaryTests(unittest.TestCase):
    def test_meter_dr_and_candidate_status(self):
        paths = {
            "triple-balance": {"dr": {"drDb": 4.182347, "roundedDr": 4}},
            "ear": {"dr": {"roundedDr": 5}},
            "room-binaural": {"dr": 3.2},
            "saf-binaural": {"dr": {"drDb": 0.0, "roundedDr": 0}},
        }
        qc = {"measurements": {"paths": paths}, "status": "passed"}
        summary = extract_summary(qc, {"status": "candidate_passed"})
        self.assertEqual(
            [m["dr"] for m in summary["paths"].values()], [4.182347, 5, 3.2, 0.0]
        )
        self.assertIs(summary["build"]["candidate_passed"], True)
        self.assertIn("DR=4.2", render_text(summary))
        self.assertIn("candidate_passed", render_text(summary))
        self.assertIs(
            extract_summary(qc, {"status": "candidate_failed"})["build"][
                "candidate_passed"
            ],
            False,
        )
        self.assertIsNone(extract_summary(qc, None)["build"])

    def test_all_channels_keep_order_and_measured_zero(self):
        labels = "L R C LFE Lb Rb Ls Rs Ltf Rtf Ltr Rtr".split()
        meter = {
            "dr": {"drDb": 10.5},
            "channels": [
                {"label": label, "dr_db": float(i), "rms_3s": {"span_db": i + 0.25}}
                for i, label in enumerate(labels)
            ],
        }
        tracks = {"channels": [
            {"label": "L", "digital_silence": True, "dr_db": None},
            {"label": "front-l", "dr_db": 8.25, "rms_3s": {"span_db": 0.0}},
        ]}
        qc = {
            "status": "passed",
            "warnings": [{"code": "lfe_low_dr"}],
            "measurements": {
                "tracks": tracks,
                "paths": {"ear": meter, "triple-balance": meter},
                "downmix": {"mono": {"channels": [{"label": "Mono", "dr_db": 8.5}]}},
            },
            "codecs": {"apac": {"meter": meter}},
        }
        result = extract_summary(qc, None)
        for row in (result["paths"]["ear"], result["paths"]["triple-balance"],
                    result["codecs"]["apac"]):
            self.assertEqual([ch["label"] for ch in row["channels"]], labels)
            self.assertEqual(row["channels"][0]["dr_db"], 0.0)
            self.assertEqual(row["channels"][3]["rms_3s_span_db"], 3.25)
        text = render_text(result)
        self.assertEqual(text.count("   LFE\n"), 3)
        self.assertEqual(text.count("   Rtr\n"), 3)
        self.assertIn("L (silent)", text)
        self.assertIn("front-l", text)
        self.assertIn("Mono", text)
        self.assertIn("lfe_low_dr", text)
        self.assertEqual(result["status"], "passed")

    def test_diagnostic_checks_surface_center_dr_and_peak_headroom(self):
        qc = {
            "status": "passed",
            "measurements": {
                "max_dbtp": -3.1,
                "paths": {
                    "triple-balance": {
                        "dr": {"drDb": 9.7},
                        "soundfield": {"center_fraction": 0.0},
                    },
                    "ear": {"dr": {"drDb": 7.9}},
                    "room-binaural": {"dr": {"drDb": 11.1}},
                    "saf-binaural": {"dr": {"drDb": 9.9}},
                },
            },
        }
        result = extract_summary(qc, None)
        diag = result["diagnostics"]
        self.assertTrue(diag["center_near_zero"])
        self.assertTrue(diag["multichannel_dr_below_binaural"])
        self.assertAlmostEqual(diag["peak_gap_to_minus1_db"], 2.1, places=5)
        self.assertAlmostEqual(diag["speaker_minus_binaural_dr"], -3.2, places=5)
        text = render_text(result)
        self.assertIn("[Diagnostic Checks]", text)
        self.assertIn("physical center C% < 1.0%", text)
        self.assertIn("multichannel DR inversion", text)
        self.assertIn("below the -1.0 dBTP target", text)
        self.assertNotIn("target 8-15%", text)
