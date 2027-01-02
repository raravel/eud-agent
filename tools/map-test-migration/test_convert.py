import tempfile
import unittest
from pathlib import Path

from convert import convert_generator, convert_js, mtest, stage
from compare import compare


class Reports(unittest.TestCase):
    def test_never_certify_missing_checks_or_failed_baselines(self):
        def report(status, ticks):
            return {"runtime": {"status": "ok"}, "script": {"status": status,
                    "expects": [{"ok": status == "passed", "frame": t} for t in ticks]}}
        ok = report("passed", [20, 30])
        failed = report("failed", [20, 30])
        empty = report("passed", [])
        for a, b, category in [
            (ok, report("passed", [30, 20]), "passed"),
            (ok, report("passed", [20, 31]), "timing_changed"),
            (ok, empty, "checks_changed"), (empty, empty, "no_checks"),
            (failed, failed, "baseline_issue"), (ok, failed, "regression"),
            (None, ok, "missing"), (ok, None, "missing"),
        ]:
            with self.subTest(category=category):
                self.assertEqual(compare(a, b)["result"], category)


class Conversion(unittest.TestCase):
    def test_generator_keeps_literals_and_handles_nested_actions(self):
        script = convert_generator("""// @player tester
function* repeat(t) {
    for (const k of ['1', '2']) { yield t.key(k); yield t.wait(3); }
}
function* test(t) {
    const note = "yield t.wait(2)";
    yield* repeat(t);
    t.chat('hello');
    yield t.until(() => t.text().includes(note), 99);
}
""")["p1.js"]
        self.assertIn('const note = "yield t.wait(2)";', script)
        self.assertIn("// @network lan\n", script)
        self.assertIn("// @player tester", script)
        self.assertIn("await test(driver)", script)
        self.assertNotIn("yield* repeat", script)
        self.assertIn("expect.required(r.stoppedBy)", script)

    def test_generator_rejects_unhandled_multiplayer_and_invalid_input(self):
        for source in ("function* test(t) { t.player(2).leave(); }",
                       "function* test(t) { yield 123; }",
                       "function* test(t) { yield t.wait("):
            with self.subTest(source=source), self.assertRaises(ValueError):
                convert_generator(source)

    def test_view_and_initial_offset(self):
        self.assertEqual(mtest("view 40,128"), "view.centerOn(40, 128);")
        self.assertEqual(convert_js("function* test(t) {yield t.wait(4);}"),
                         {"p1.js": "await control.advance(3);\n"})

    def test_inputs_and_text(self):
        self.assertIn('press("Space", {ticks: 8})', mtest("key SPACE"))
        check = mtest('expect text not contains "Wave"')
        self.assertIn(".not.toContain", check)
        self.assertIn(r"\x00-\x1f", check)
        with self.assertRaises(ValueError):
            mtest("unknown 1")

    def test_lan_departure(self):
        files = convert_js("""// @players 2
function* test(t) {
    yield t.wait(50);
    t.player(2).leave();
    yield t.wait(30);
    t.expect(t.units()).toBe(1);
}""")
        self.assertEqual(files["p2.js"], "await control.advance(49);\nawait control.quit();\n")
        self.assertIn("advance(30)", files["p1.js"])
        with self.assertRaises(ValueError):
            convert_js("function* test(t){ t.player(2).drop(); }")

    def test_staging_is_repeatable_and_never_overwrites(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            project = root / "project"
            tests = project / "tests"
            tests.mkdir(parents=True)
            old = tests / "title.mtest"
            old.write_text("wait 4")
            out = root / "stage"
            self.assertEqual(stage(project, out), stage(project, out))
            old.write_text("wait 5")
            self.assertEqual(stage(project, out)[0]["status"], "review")
            self.assertEqual((out / "tests/title.test.js").read_text(), "await control.advance(2);\n")
            self.assertEqual(old.read_text(), "wait 5")
            with self.assertRaises(ValueError):
                stage(project, tests)
