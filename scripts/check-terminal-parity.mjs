// Run the released suite against the native decode boundary. The released
// run_reviewer still owns schema validation, source attribution and status.
import {execFileSync} from "node:child_process";
import {resolve} from "node:path";

const [checkout, binary] = process.argv.slice(2).map(p => resolve(p));
const python = process.env.PYTHON || (process.platform === "win32" ? "python" : "python3");
const script = `
import hashlib, importlib.util, json, pathlib, subprocess, sys, unittest
root, binary = sys.argv[1:]
sys.path.insert(0, root)
from skills.autoreview.tests import test_terminal_report_authority as suite
pinned = pathlib.Path(root, "skills/autoreview/scripts/autoreview")
assert hashlib.sha256(pinned.read_bytes()).hexdigest() == "ec12a9767b33f5f1cf9172879626d1399c4b0e41ea6177a15c60980ac385ba47"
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
