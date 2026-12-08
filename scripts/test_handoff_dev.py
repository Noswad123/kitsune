"""KIT-0007 tooling contracts. No builds, sockets, servers, or real handoffs.

Prefer a disk-backed TMPDIR; normal runners fall back to a verified user cache.
Only fake tools execute.
"""

import json
import os
from pathlib import Path
import re
import shlex
import shutil
import signal
import subprocess
import sys
import tempfile
import unittest


ROOT = Path(__file__).resolve().parent.parent


def fixture_parent():
    candidates = [os.environ.get("TMPDIR"),
                  str(Path(os.environ.get("XDG_CACHE_HOME") or Path.home() / ".cache") / "agent-test-runs"),
                  str(Path.home() / ".cache/agent-test-runs")]
    for candidate in candidates:
        if not candidate:
            continue
        parent = Path(candidate).resolve()
        if any(parent == p or p in parent.parents
               for p in (Path("/tmp"), Path("/dev/shm"), Path("/var/tmp"), Path("/private/tmp"))):
            continue
        probe = parent
        while not probe.exists():
            probe = probe.parent
        if not probe.is_dir() or not os.access(probe, os.W_OK):
            continue
        # Portable path/space checks plus host mount-type verification.
        if sys.platform == "linux":
            with Path("/proc/self/mountinfo").open() as stream:
                mounts = stream.read(1024 * 1024)
                if stream.read(1):
                    raise RuntimeError("mount table exceeds fixture verification bound")
            matching = []
            for line in mounts.splitlines():
                fields, filesystem = line.split(" - ", 1)
                mount = Path(re.sub(r"\\([0-7]{3})", lambda m: chr(int(m[1], 8)), fields.split()[4]))
                if mount == probe or mount in probe.parents:
                    matching.append((len(mount.parts), filesystem.split()[0]))
            if not matching or max(matching)[1] in ("tmpfs", "ramfs", "devtmpfs"):
                continue
        elif sys.platform == "darwin":
            result = subprocess.run(["/sbin/mount"], check=True, capture_output=True,
                                    text=True, timeout=2)
            matching = []
            for line in result.stdout.splitlines():
                match = re.search(r" on (.+) \(([^,)]+)", line)
                if match:
                    mount = Path(match[1])
                    if mount == probe or mount in probe.parents:
                        matching.append((len(mount.parts), match[2]))
            if not matching or max(matching)[1] in ("tmpfs", "ramfs", "mfs"):
                continue
        if shutil.disk_usage(probe).free < 1024 * 1024:
            continue
        parent.mkdir(parents=True, exist_ok=True)
        return parent
    raise RuntimeError("No disk-backed fixture directory available; set TMPDIR to a disk-backed directory")


@unittest.skipUnless(os.name == "posix", "Unix handoff tooling")
class HandoffDevTests(unittest.TestCase):
    def setUp(self):
        parent = fixture_parent()
        self.temp = tempfile.TemporaryDirectory(prefix="handoff-contract-", dir=parent)
        self.root = Path(self.temp.name)
        self.addCleanup(self.cleanup)
        self.repo = self.root / "source checkout"
        scripts = self.repo / "scripts"
        scripts.mkdir(parents=True)
        shutil.copyfile(ROOT / "justfile", self.repo / "justfile")
        # Exercise the shipped entry point, including its future Python wrapper.
        for name in ("live_handoff_dev.sh", "dev.py", "handoff_dev.py"):
            source = ROOT / "scripts" / name
            if source.exists():
                shutil.copy(source, scripts / name)
        self.tools = self.root / "tools"
        self.tools.mkdir()
        for name in ("bash", "sh", "dirname"):
            tool = shutil.which(name)
            if not tool:
                self.skipTest(f"{name} unavailable")
            (self.tools / name).symlink_to(tool)
        (self.tools / "python3").symlink_to(sys.executable)
        self.write_script(self.tools / "uname", "print('Linux')")
        self.home = self.root / "home"
        self.home.mkdir()
        self.log = self.root / "calls.jsonl"
        self.artifact = self.root / "external cargo output/triple/debug/kitsune"
        self.write_binary(self.artifact, "cargo-artifact")
        self.stale = self.repo / "target/debug/kitsune"
        self.write_binary(self.stale, "stale-default")
        self.endpoint = self.root / "source endpoint.json"
        self.endpoint.write_text(json.dumps({
            "socket_path": str(self.root / "source api.sock"),
            "client_socket_path": str(self.root / "source client.sock"),
        }))
        # Do not inherit a caller's sockets, tool hooks, Cargo config, or HOME.
        self.env = {
            "PATH": str(self.tools), "HOME": str(self.home),
            "TMPDIR": str(self.root), "PYTHONDONTWRITEBYTECODE": "1",
            "XDG_DATA_HOME": str(self.home / ".local/share"),
            "XDG_CACHE_HOME": str(self.home / ".cache"),
            "XDG_CONFIG_HOME": str(self.home / ".config"),
            "CARGO_HOME": str(self.root / "cargo home"),
            "CARGO_TARGET_DIR": str(self.root / "configured target"),
            "KITSUNE_SOCKET_PATH": str(self.root / "source api.sock"),
            "KITSUNE_CLIENT_SOCKET_PATH": str(self.root / "source client.sock"),
            "RECORD": str(self.log), "ARTIFACT": str(self.artifact),
            "ENDPOINT_METADATA": str(self.endpoint),
        }
        self.write_script(self.tools / "zig", self.record_code("zig") + "\nprint('0.15.2')")
        self.write_script(self.tools / "brew", self.record_code("brew") + "\nsys.exit(1)")
        self.write_script(self.tools / "cargo", self.record_code("cargo") + """
print(json.dumps({'reason': 'compiler-artifact',
    'target': {'name': 'unrelated', 'kind': ['bin']},
    'executable': '/not/a/kitsune'}))
if not os.environ.get('NO_ARTIFACT'):
    print(json.dumps({'reason': 'compiler-artifact',
        'target': {'name': 'kitsune', 'kind': ['bin']},
        'executable': os.environ['ARTIFACT']}))
sys.exit(int(os.environ.get('CARGO_FAIL', '0')))
""")
        self.write_script(scripts / "sign_dev_binary.sh", self.record_code("sign") + """
sys.exit(int(os.environ.get('SIGN_FAIL', '0')))
""")

    def write_script(self, path, body):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(f"#!{sys.executable}\n{body}\n")
        path.chmod(0o755)

    def cleanup(self):
        # Production intentionally freezes retained directories against replacement.
        for path in self.root.rglob('*'):
            if path.is_dir() and not path.is_symlink():
                path.chmod(0o700)
        self.temp.cleanup()

    def record_code(self, tool):
        return f"""
import json, os, sys
from pathlib import Path
with Path(os.environ['RECORD']).open('a') as stream:
    stream.write(json.dumps({{'tool': {tool!r}, 'args': sys.argv[1:],
        'exe': sys.argv[0], 'zig': os.environ.get('ZIG'),
        'socket': os.environ.get('KITSUNE_SOCKET_PATH'),
        'client': os.environ.get('KITSUNE_CLIENT_SOCKET_PATH'),
        'target': os.environ.get('CARGO_TARGET_DIR')}}) + '\\n')
"""

    def write_binary(self, path, identity):
        # Even accidental invocation of the stale path cannot reach an API.
        self.write_script(path, self.record_code(identity) + """
print(Path(os.environ['ENDPOINT_METADATA']).read_text())
if 'live-handoff' in sys.argv:
    if os.environ.get('HANDOFF_SIGNAL'):
        import signal, time
        os.kill(os.getppid(), signal.SIGTERM)
        time.sleep(1)
    if os.environ.get('HANDOFF_SLEEP'):
        import time
        time.sleep(1)
    sys.exit(int(os.environ.get('HANDOFF_FAIL', '0')))
""")

    def invoke(self, *args, cwd=None, recipe=False, **env):
        if recipe:
            just = shutil.which("just")
            if not just:
                self.skipTest("just unavailable")
            command = [just, '--justfile', str(self.repo / 'justfile'), 'handoff', *args]
        else:
            command = [str(self.tools / "bash"),
                       str(self.repo / "scripts/live_handoff_dev.sh"), *args]
        with subprocess.Popen(command, cwd=cwd or self.repo, env={**self.env, **env},
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                              text=True, start_new_session=True) as process:
            try:
                stdout, stderr = process.communicate(timeout=10)
                return subprocess.CompletedProcess(command, process.returncode, stdout, stderr)
            finally:
                # Stop owned descendants before TemporaryDirectory teardown.
                try:
                    os.killpg(process.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                process.wait(timeout=2)

    def calls(self, tool=None):
        calls = [json.loads(line) for line in self.log.read_text().splitlines()] if self.log.exists() else []
        return [call for call in calls if tool is None or call['tool'] == tool]

    def handoffs(self):
        return [call for call in self.calls() if 'live-handoff' in call['args']]

    def stage(self):
        call = self.handoffs()[-1]
        return Path(call['args'][call['args'].index('--import-exe') + 1])

    def assert_no_handoff_or_stage(self):
        self.assertEqual(self.handoffs(), [])
        libexec = self.home / ".local/libexec"
        self.assertEqual([p for p in libexec.rglob('*') if p.is_file()], [])

    def test_cargo_json_external_artifact_with_spaces_is_staged_and_retained(self):
        result = self.invoke()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len(self.handoffs()), 1)
        call = self.handoffs()[0]
        self.assertEqual(call['tool'], 'cargo-artifact')
        stage = Path(call['args'][call['args'].index('--import-exe') + 1])
        self.assertEqual(stage.parent.parent,
                         self.home / '.local/libexec/arcana-dev/kitsune/handoff')
        self.assertEqual(Path(call['exe']), stage)
        self.assertEqual(stage.stat().st_mode & 0o777, 0o500)
        self.assertEqual(stage.parent.stat().st_mode & 0o777, 0o500)
        receipt = json.loads((stage.parent / 'receipt.json').read_text())
        self.assertEqual(receipt['executable'], str(stage))
        self.assertEqual(receipt['source_api_socket'], self.env['KITSUNE_SOCKET_PATH'])
        expected = shlex.join(['env', '-u', 'KITSUNE_CLIENT_SOCKET_PATH',
                              f"KITSUNE_SOCKET_PATH={self.env['KITSUNE_SOCKET_PATH']}", str(stage), 'client'])
        self.assertEqual(receipt['reconnect_command'], expected)
        self.assertIn(f'Reconnect (connect-only, no autostart): {expected}\n', result.stderr)
        self.assertLess(result.stderr.index(expected), result.stderr.index('+ '))
        self.assertEqual(stage.read_bytes(), self.artifact.read_bytes())
        self.assertNotEqual(stage, self.artifact)
        self.assertEqual(call['socket'], self.env['KITSUNE_SOCKET_PATH'])
        self.assertEqual(call['client'], self.env['KITSUNE_CLIENT_SOCKET_PATH'])
        cargo = self.calls('cargo')[0]
        self.assertIn('--message-format=json-render-diagnostics', cargo['args'])
        self.assertEqual(cargo['target'], self.env['CARGO_TARGET_DIR'])
        output = result.stdout + result.stderr
        self.assertIn(str(stage), output)
        self.assertIn('reconnect', output.lower())
        self.assertIn(self.env['KITSUNE_SOCKET_PATH'], output)
        self.assertEqual(self.calls('sign')[0]['args'], [str(stage)])
        self.artifact.write_text('subsequent build')
        self.assertNotEqual(stage.read_bytes(), self.artifact.read_bytes())

    def test_installed_brew_zig_fallback_without_installation(self):
        self.write_script(self.tools / 'zig', self.record_code('zig') + "\nprint('0.17.1')")
        prefix = self.root / 'brew prefix'
        zig = prefix / 'bin/zig'
        self.write_script(zig, self.record_code('brew-zig') + "\nprint('0.15.2')")
        self.write_script(self.tools / 'brew', self.record_code('brew') + f"\nprint({str(prefix)!r})")
        result = self.invoke()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.calls('brew')[0]['args'], ['--prefix', 'zig@0.15'])
        self.assertEqual(self.calls('cargo')[0]['zig'], str(zig))

    def test_invalid_explicit_zig_stops_before_build_or_handoff(self):
        result = self.invoke(ZIG=str(self.root / 'missing zig'))
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(self.calls('cargo'), [])
        self.assertEqual(self.calls('sign'), [])
        self.assert_no_handoff_or_stage()

    def test_build_failure_after_artifact_message_never_handoffs(self):
        result = self.invoke(CARGO_FAIL='42')
        self.assertEqual(result.returncode, 42, result.stderr)
        self.assertEqual(self.calls('sign'), [])
        self.assert_no_handoff_or_stage()

    def test_missing_cargo_artifact_never_uses_stale_default(self):
        result = self.invoke(NO_ARTIFACT='1')
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(self.calls('sign'), [])
        self.assert_no_handoff_or_stage()

    def test_no_build_accepts_explicit_absolute_binary_with_spaces(self):
        result = self.invoke('--no-build', '--bin', str(self.artifact))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.calls('cargo'), [])
        self.assertEqual(self.calls('zig'), [])
        self.assertEqual(len(self.handoffs()), 1)
        self.assertEqual(self.handoffs()[0]['tool'], 'cargo-artifact')

    def test_just_handoff_explicit_bin_path_is_literal_and_never_builds(self):
        selected = self.root / "supplied $(touch injected) ; 'quoted' binary"
        self.write_binary(selected, 'supplied-artifact')
        self.write_script(self.tools / 'touch', self.record_code('unexpected-touch'))
        result = self.invoke(recipe=True, BIN=str(selected))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.calls('cargo'), [])
        self.assertEqual(self.calls('zig'), [])
        self.assertEqual(self.calls('unexpected-touch'), [])
        self.assertEqual(len(self.handoffs()), 1)
        self.assertEqual(self.handoffs()[0]['tool'], 'supplied-artifact')
        self.assertEqual(self.stage().read_bytes(), selected.read_bytes())
        self.assertEqual(self.handoffs()[0]['socket'], self.env['KITSUNE_SOCKET_PATH'])

    def test_just_handoff_bin_with_spaces_and_dry_run_executes_no_tools(self):
        before = {str(p.relative_to(self.root)): (p.stat().st_mode,
                  p.read_bytes() if p.is_file() else None) for p in self.root.rglob('*')}
        result = self.invoke(recipe=True, BIN=str(self.artifact), HANDOFF_ARGS='--dry-run')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(str(self.artifact), result.stdout)
        after = {str(p.relative_to(self.root)): (p.stat().st_mode,
                 p.read_bytes() if p.is_file() else None) for p in self.root.rglob('*')}
        self.assertEqual(after, before)
        self.assertEqual(self.calls(), [])
        self.assert_no_handoff_or_stage()

    def test_just_handoff_bin_name_still_builds(self):
        result = self.invoke(recipe=True, BIN='kitsune')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len(self.calls('cargo')), 1)
        self.assertEqual(len(self.handoffs()), 1)
        self.assertEqual(self.handoffs()[0]['tool'], 'cargo-artifact')
        self.assertEqual(self.stage().read_bytes(), self.artifact.read_bytes())

    def test_dry_run_writes_nothing_and_executes_no_build_or_handoff_tools(self):
        def snapshot():
            return {str(p.relative_to(self.root)): (p.stat().st_mode,
                    p.read_bytes() if p.is_file() else None)
                    for p in self.root.rglob('*')}
        before = snapshot()
        result = self.invoke('--dry-run')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(snapshot(), before)
        self.assertEqual(self.calls(), [])
        self.assert_no_handoff_or_stage()

    def test_normal_runner_admission_without_disk_tmpdir_uses_private_home_cache(self):
        code = """
import json, signal, sys
from scripts.test_handoff_dev import HandoffDevTests
case = HandoffDevTests()
for sig in (signal.SIGINT, signal.SIGTERM):
    signal.signal(sig, lambda signum, frame: sys.exit(128 + signum))
try:
    case.setUp()
    root = case.root
    print(json.dumps({'root': str(root), 'parent': str(root.parent)}), flush=True)
finally:
    case.doCleanups()
assert not root.exists(), 'owned fixture was not cleaned'
"""
        cache = self.home / '.cache/agent-test-runs'
        for tmpdir in (None, '/tmp', str(self.root)):
            with self.subTest(TMPDIR=tmpdir):
                env = self.env.copy()
                env.pop('TMPDIR', None)
                env.pop('XDG_CACHE_HOME', None)
                if tmpdir is not None:
                    env['TMPDIR'] = tmpdir
                result = subprocess.run([sys.executable, '-B', '-c', code], cwd=ROOT,
                                        env=env, capture_output=True, text=True, timeout=10)
                self.assertEqual(result.returncode, 0, result.stderr)
                record = json.loads(result.stdout)
                self.assertEqual(Path(record['parent']), self.root if tmpdir == str(self.root) else cache)
                self.assertFalse(Path(record['root']).exists())
        self.assertEqual(list(cache.iterdir()), [])

    def test_outside_attached_session_requires_explicit_target(self):
        self.env.pop('KITSUNE_SOCKET_PATH')
        self.env.pop('KITSUNE_CLIENT_SOCKET_PATH')
        result = self.invoke()
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(self.calls('cargo'), [])
        self.assert_no_handoff_or_stage()

    def test_sign_failure_cleans_unused_stage(self):
        result = self.invoke(SIGN_FAIL='23')
        self.assertEqual(result.returncode, 23, result.stderr)
        self.assert_no_handoff_or_stage()
        self.assertEqual(list((self.home / '.local/libexec').rglob('handoff-*')), [])

    def test_release_build_is_locked_and_uses_reported_artifact(self):
        result = self.invoke('kitsune', '--release')
        self.assertEqual(result.returncode, 0, result.stderr)
        cargo = self.calls('cargo')[0]
        self.assertIn('--release', cargo['args'])
        self.assertIn('--locked', cargo['args'])
        self.assertEqual(self.stage().read_bytes(), self.artifact.read_bytes())

    def test_no_build_release_uses_explicit_path_without_profile_guess(self):
        result = self.invoke('--release', '--no-build', '--bin', str(self.artifact))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.calls('cargo'), [])
        self.assertEqual(self.stage().read_bytes(), self.artifact.read_bytes())

    def test_no_build_requires_explicit_existing_executable(self):
        for args in (('--no-build',), ('--no-build', '--bin', 'kitsune'),
                     ('--no-build', '--bin', str(self.root / 'missing')),
                     ('--bin', str(self.artifact))):
            with self.subTest(args=args):
                result = self.invoke(*args)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(self.calls(), [])
                self.assert_no_handoff_or_stage()

    def test_relative_artifact_uses_repo_not_caller_and_preserves_target_dir(self):
        caller = self.root / 'caller'
        caller.mkdir()
        result = self.invoke(cwd=caller,
                             ARTIFACT=os.path.relpath(self.artifact, self.repo),
                             CARGO_TARGET_DIR='relative target with spaces')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.stage().read_bytes(), self.artifact.read_bytes())
        self.assertEqual(self.calls('cargo')[0]['target'], 'relative target with spaces')

    def test_cargo_fresh_artifact_is_authoritative(self):
        cargo = self.tools / 'cargo'
        cargo.write_text(cargo.read_text().replace("'executable': os.environ['ARTIFACT']",
                                                "'fresh': True, 'executable': os.environ['ARTIFACT']"))
        result = self.invoke()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.stage().read_bytes(), self.artifact.read_bytes())

    def test_explicit_socket_outside_session_and_extra_args(self):
        self.env.pop('KITSUNE_SOCKET_PATH')
        self.env.pop('KITSUNE_CLIENT_SOCKET_PATH')
        socket = str(self.root / 'explicit source.sock')
        extra = ['--expected-protocol', '42', '--expected-version=version with spaces']
        result = self.invoke('--socket', socket, '--', *extra)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.handoffs()[0]['socket'], socket)
        self.assertEqual(self.handoffs()[0]['args'][-len(extra):], extra)
        self.assertIn(socket, result.stderr)

    def test_explicit_socket_overrides_only_child_api_socket(self):
        original = self.env.copy()
        socket = str(self.root / 'explicit override.sock')
        result = self.invoke('--socket', socket)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.handoffs()[0]['socket'], socket)
        self.assertEqual(self.handoffs()[0]['client'], original['KITSUNE_CLIENT_SOCKET_PATH'])
        self.assertEqual(self.env, original)

    def test_reconnect_quotes_exact_override_and_does_not_forward_session_or_client_socket(self):
        self.env['KITSUNE_SESSION'] = 'inherited unrelated session'
        socket = str(self.root / "source socket's name.sock")
        result = self.invoke('--socket', socket)
        self.assertEqual(result.returncode, 0, result.stderr)
        stage = self.stage()
        receipt = json.loads((stage.parent / 'receipt.json').read_text())
        expected_args = ['env', '-u', 'KITSUNE_CLIENT_SOCKET_PATH',
                         f'KITSUNE_SOCKET_PATH={socket}', str(stage), 'client']
        command = receipt['reconnect_command']
        self.assertEqual(command, shlex.join(expected_args))
        self.assertEqual(shlex.split(command), expected_args)
        self.assertIn(f'Reconnect (connect-only, no autostart): {command}\n', result.stderr)
        self.assertLess(result.stderr.index(command), result.stderr.index('+ '))
        self.assertNotIn('--session', shlex.split(command))
        self.assertNotIn(self.env['KITSUNE_CLIENT_SOCKET_PATH'], command)
        self.assertNotIn(self.env['KITSUNE_SESSION'], command)
        self.assertEqual(self.handoffs()[0]['socket'], socket)

    def test_routing_conflicts_and_import_override_fail_before_tools(self):
        for args in (('--socket', ''), ('--socket', 'relative.sock'), ('--session', 'named'),
                     ('--socket', str(self.root / 'socket'), '--session', 'named'),
                     ('--', '--session=named'), ('--', '--socket=/other'),
                     ('--', '--import-exe', str(self.stale))):
            with self.subTest(args=args):
                result = self.invoke(*args)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(self.calls(), [])
                self.assert_no_handoff_or_stage()

    def test_non_executable_cargo_artifact_fails_before_stage(self):
        self.artifact.chmod(0o600)
        result = self.invoke()
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(self.calls('sign'), [])
        self.assert_no_handoff_or_stage()

    def test_stage_allocation_failure_never_signs_or_handoffs(self):
        libexec = self.home / '.local/libexec'
        libexec.parent.mkdir()
        libexec.write_text('not a directory')
        result = self.invoke()
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(self.calls('sign'), [])
        self.assertEqual(self.handoffs(), [])
        self.assertEqual(libexec.read_text(), 'not a directory')

    def test_successive_handoffs_never_replace_retained_executables(self):
        first = self.invoke()
        self.assertEqual(first.returncode, 0, first.stderr)
        old_stage = self.stage()
        old_bytes = old_stage.read_bytes()
        self.write_binary(self.artifact, 'next-artifact')
        second = self.invoke()
        self.assertEqual(second.returncode, 0, second.stderr)
        self.assertNotEqual(self.stage(), old_stage)
        self.assertEqual(old_stage.read_bytes(), old_bytes)
        self.assertEqual(self.stage().read_bytes(), self.artifact.read_bytes())

    def test_unknown_cli_failure_retains_stage_and_reports_cleanup_policy(self):
        result = self.invoke(HANDOFF_FAIL='19')
        self.assertEqual(result.returncode, 19, result.stderr)
        self.assertTrue(self.stage().is_file())
        self.assertIn('ownership is unknown', result.stderr)
        self.assertIn('verifying no server uses it', result.stderr)
        self.assertIn(str(self.stage()), result.stderr)

    def test_timeout_retains_stage_after_stopping_cli(self):
        result = self.invoke('--timeout', '0.1', HANDOFF_SLEEP='1')
        self.assertNotEqual(result.returncode, 0)
        self.assertTrue(self.stage().is_file())
        self.assertIn('ownership is unknown', result.stderr)

    def test_interruption_retains_stage(self):
        result = self.invoke(HANDOFF_SIGNAL='1')
        self.assertEqual(result.returncode, 143, result.stderr)
        self.assertTrue(self.stage().is_file())
        self.assertIn('ownership is unknown', result.stderr)
