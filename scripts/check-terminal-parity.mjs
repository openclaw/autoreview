import { referenceRelease } from "./reference-release.mjs";
// Run the released suite against the native decode boundary. The released
// run_reviewer still owns schema validation, source attribution and status.
import {execFileSync} from "node:child_process";
import {resolve} from "node:path";

const [checkout, binary] = process.argv.slice(2).map(p => resolve(p));
const release = referenceRelease(resolve(checkout, "skills/autoreview/scripts/autoreview"));
console.log("Terminal parsing and authority comparison with", release);
const python = process.env.PYTHON || (process.platform === "win32" ? "python" : "python3");
const script = String.raw`
import hashlib, importlib.util, json, os, pathlib, subprocess, sys, tempfile, unittest
root, binary = sys.argv[1:]
sys.path.insert(0, root)
from skills.autoreview.tests import test_terminal_report_authority as suite
pinned = pathlib.Path(root, "skills/autoreview/scripts/autoreview")
load = suite.load_helper
def with_native_decoder():
    module = load()
    oracle = module["extract_json"]
    def decode(raw):
        p = subprocess.run([binary, "decode-result"], input=raw.encode("utf-8"), capture_output=True, timeout=10)
        try:
            expected = oracle(raw)
        except SystemExit:
            if p.returncode == 0:
                raise AssertionError("native decoder accepted a rejected result")
            raise
        if p.returncode:
            raise AssertionError("native decoder refused an accepted result")
        parsed = json.loads(p.stdout)
        assert parsed == expected
        return parsed
    module["run_reviewer"].__globals__["extract_json"] = module["extract_json"] = decode
    return module
suite.load_helper = with_native_decoder
tests = unittest.defaultTestLoader.loadTestsFromModule(suite)
assert tests.countTestCases() >= 15
source = pinned.with_name("autoreview_test.py")
spec = importlib.util.spec_from_file_location("release_amp_suite",source)
amp = importlib.util.module_from_spec(spec)
spec.loader.exec_module(amp)
original = amp.AUTOREVIEW.attest_amp_stream
def attest(raw, workspace):
    result = subprocess.run([binary,"check-amp-stream","--workspace",str(workspace)],
                            input=raw.encode(),capture_output=True,timeout=10)
    try:
        expected = original(raw,workspace)
    except SystemExit:
        if result.returncode == 0: raise AssertionError("native accepted a rejected Amp stream")
        raise
    assert result.returncode == 0 and json.loads(result.stdout) is expected
    return expected
amp.AUTOREVIEW.attest_amp_stream = attest
class AmpCompletion(unittest.TestCase):
    def test_private_artifact_and_process_outcome(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            work = root / "empty"
            work.mkdir(mode=0o700)
            report = root / "review-result.json"
            error = root / "review-error.txt"
            stream = amp.amp_test_stream(work)
            def collect(raw=stream, code=0):
                return subprocess.run([binary,"amp-completion","--runtime-dir",str(root),"--exit-code",str(code)],
                                      input=raw.encode(),capture_output=True,timeout=10)
            if os.name == "nt":
                result = collect()
                self.assertNotEqual(result.returncode,0)
                self.assertIn(b"POSIX",result.stderr)
                self.assertFalse(result.stdout)
                return
            def compare(raw=stream,code=0):
                result = collect(raw,code)
                process = subprocess.CompletedProcess([],code,raw,"")
                try:
                    expected = amp.AUTOREVIEW.amp_review_result(process,work,error,report)
                except amp.AUTOREVIEW.ReviewerUnavailable:
                    self.assertNotEqual(result.returncode,0)
                    self.assertFalse(result.stdout)
                else:
                    self.assertEqual(result.returncode,0)
                    self.assertTrue(result.stdout == expected.encode(),"native private report bytes differ")
            compare()
            report.write_bytes('{"findings":[],\r\n"note":"📄"}'.encode())
            report.chmod(0o600)
            compare()
            compare(raw=amp.amp_test_stream(work,tool_error=True))
            compare(raw=amp.amp_test_stream(work,tools=["extra"]))
            compare(code=7)
            compare(raw="incomplete",code=124)
            error.write_text("private error",encoding="utf8")
            error.chmod(0o600)
            compare()
            error.unlink()
            report.chmod(0o644)
            compare()
            report.chmod(0o600)
            report.write_bytes(b"\xff")
            compare()
            report.write_text("x"*2_000_001,encoding="ascii")
            compare()
            report.write_text("📄"*2_000_000,encoding="utf8")
            compare()
            report.unlink()
            private = root / "private"
            private.write_text("unrelated data",encoding="utf8")
            private.chmod(0o600)
            report.symlink_to(private)
            compare()
            report.unlink()
            os.link(private,report)
            result = collect()
            self.assertNotEqual(result.returncode,0)
            self.assertFalse(result.stdout)
tests.addTest(AmpCompletion("test_private_artifact_and_process_outcome"))
class OpenClawPolicy(unittest.TestCase):
    def test_overrides_match_the_released_policy(self):
        grants = {"allow":["read"],"alsoAllow":["write"],"sandbox":{"tools":{"allow":["read"]}},
                  "byProvider":{"fixture":{"allow":["read"]},"second":{"alsoAllow":["write"]}}}
        agents = {"defaults":{"model":{"primary":"fixture/main","fallbacks":["other"]},"skills":["ambient"]},
                  "entries":{"one":{"model":"fixture/main","tools":grants,"nativeRuntimeConsent":["codex"]},
                             "two":{"model":{"primary":"fixture/main","fallbacks":["other"]}}}}
        for agent_settings,tools in [({},{}),(agents,grants),({"defaults":{"model":"selected"}},{}),
                                     ({"defaults":{"model":None},"entries":{}},{"byProvider":{}})]:
            with self.subTest():
                raw = json.dumps({"agents":agent_settings,"tools":tools}).encode()
                result = subprocess.run([binary,"openclaw-policy"],input=raw,capture_output=True,timeout=10)
                self.assertEqual(result.returncode,0)
                self.assertEqual(json.loads(result.stdout),amp.AUTOREVIEW.openclaw_review_overrides(agent_settings,tools))
        for invalid in [{},{"agents":{}},{"agents":[],"tools":{}},{"agents":{"entries":[]},"tools":{}},
                        {"agents":{"entries":{"one":"invalid"}},"tools":{}},{"agents":{},"tools":{"byProvider":[]}}]:
            result = subprocess.run([binary,"openclaw-policy"],input=json.dumps(invalid).encode(),capture_output=True,timeout=10)
            self.assertNotEqual(result.returncode,0)
            self.assertFalse(result.stdout)
tests.addTest(OpenClawPolicy("test_overrides_match_the_released_policy"))
class FenceFraming(unittest.TestCase):
    def test_vendor_fences_and_jsonl_use_distinct_line_rules(self):
        oracle = load()["extract_json"]
        for boundary in ("\n","\r","\r\n","\v","\f","\x1c","\x1d","\x1e","\x85","\u2028","\u2029"):
            for ascii_only in (False,True):
                payload = {"findings":[],"note":"first\u2028second"}
                fenced = chr(96)*3+"json"+boundary+json.dumps(payload,ensure_ascii=ascii_only)+boundary+chr(96)*3
                raw = json.dumps({"type":"result","result":fenced},ensure_ascii=False)
                native = subprocess.run([binary,"decode-result"],input=raw.encode(),capture_output=True,timeout=10)
                try:
                    expected = oracle(raw)
                except SystemExit:
                    self.assertNotEqual(native.returncode,0)
                    self.assertFalse(native.stdout)
                else:
                    self.assertEqual(native.returncode,0)
                    self.assertEqual(json.loads(native.stdout),expected)
tests.addTest(FenceFraming("test_vendor_fences_and_jsonl_use_distinct_line_rules"))
for name in ["test_amp_isolation_probe_rejects_native_windows", "test_amp_stream_attestation_rejects_bad_events", "test_amp_stream_attestation_preserves_unicode_json_strings",
             "test_amp_stream_attestation_keeps_line_framing_and_noise_guards",
             "test_amp_run_keeps_review_prompt_out_of_outer_agent",
             "test_amp_review_result_preserves_unicode_stream_and_private_report",
             "test_amp_failed_process_and_invalid_artifact_keep_runtime_guards",
             "test_amp_run_surfaces_direct_generation_failure"]:
    tests.addTest(amp.AutoreviewAmpTests(name))
sys.exit(0 if unittest.TextTestRunner().run(tests).wasSuccessful() else 1)
`;
execFileSync(python, ["-I","-B","-c",script,checkout,binary], {stdio:"inherit"});
