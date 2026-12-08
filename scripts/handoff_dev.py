"""Build and stage a retained executable for an explicitly targeted live handoff.

Stages live in ~/.local/libexec/arcana-dev/kitsune/handoff/<unique>/kitsune.
Each stage includes a read-only receipt.json recording source routing, not proof
of completion. No shell history, launcher, or Arcana installation is changed.
No installation directory override is used. Never prune successful or uncertain
stages automatically: a server may still own them, even when the CLI fails.
"""

import argparse
import json
import os
from pathlib import Path
import shlex
import shutil
import signal
import subprocess
import sys
import tempfile

# Direct invocation must be as non-mutating as the shell wrapper's python -B.
sys.dont_write_bytecode = True
import dev


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("binary", nargs="?", choices=("kitsune",))
    parser.add_argument("--bin", default="kitsune", metavar="NAME_OR_PATH",
                        help="kitsune builds via Cargo; a path requires --no-build")
    parser.add_argument("--no-build", action="store_true",
                        help="requires --bin PATH; never searches target/ or PATH")
    parser.add_argument("--release", action="store_true",
                        help="build release profile; with --no-build, use the explicit path unchanged")
    parser.add_argument("--socket", help="absolute source API socket; overrides inherited API socket for CLI only")
    parser.add_argument("--dry-run", action="store_true",
                        help="print plan only; no tool probes, builds, signing, API calls, or writes")
    parser.add_argument("--timeout", type=float, default=120,
                        help="handoff CLI deadline in seconds (default: 120); expiry retains stage")
    values = list(sys.argv[1:] if argv is None else argv)
    extra = []
    if "--" in values:
        split = values.index("--")
        extra, values = values[split + 1:], values[:split]
    args = parser.parse_args(values)
    if sys.platform not in ("linux", "darwin"):
        parser.error("live handoff is supported only on Linux and macOS")
    # Routing and importer identity must not be overridden by forwarded flags.
    for value in extra:
        if value.split("=", 1)[0] in ("--socket", "--session", "--import-exe"):
            parser.error("forwarded --socket, --session and --import-exe are not allowed; use --socket before --")
    socket = args.socket if args.socket is not None else os.environ.get("KITSUNE_SOCKET_PATH")
    if not socket or not Path(socket).is_absolute():
        parser.error("an absolute --socket or inherited KITSUNE_SOCKET_PATH is required; no default is guessed")
    if not 0 < args.timeout < float("inf"):
        parser.error("--timeout must be finite and positive")
    explicit = args.bin != "kitsune"
    if args.no_build != explicit:
        parser.error("--no-build requires --bin PATH; --bin PATH requires --no-build")
    executable = Path(args.bin).absolute() if explicit else None
    if executable is not None and (not executable.is_file() or not os.access(executable, os.X_OK)):
        parser.error(f"not an executable file: {executable}")
    profile = "release" if args.release else "debug"
    directory = Path.home() / ".local/libexec/arcana-dev/kitsune/handoff"
    if args.dry_run:
        source = str(executable) if explicit else f"Cargo JSON executable ({profile}, --locked; not built or probed)"
        print(f"Dry run: source {source}")
        print(f"Would copy to {directory}/<unique>/kitsune, sign, write receipt.json, and make read-only.")
        print(f"Would invoke staged CLI: server live-handoff --import-exe <stage> {shlex.join(extra)}")
        print(f"Source API socket: {socket}; compatibility and reachability NOT checked.")
        print("Clients must reconnect explicitly after handoff.")
        return 0

    stage_dir = None
    attempted = False
    previous = {sig: signal.getsignal(sig) for sig in (signal.SIGINT, signal.SIGTERM)}

    def interrupted(signum, frame):
        for sig in previous:
            signal.signal(sig, signal.SIG_IGN)
        raise SystemExit(128 + signum)

    for sig in previous:
        signal.signal(sig, interrupted)
    try:
        if executable is None:
            executable = dev.build(profile=profile)
        if not executable.is_file() or not os.access(executable, os.X_OK):
            raise RuntimeError(f"Cargo reported a missing or non-executable artifact: {executable}")
        directory.mkdir(parents=True, exist_ok=True)
        # Do not lose ownership if a signal arrives between mkdir and assignment.
        mask = signal.pthread_sigmask(signal.SIG_BLOCK, previous)
        try:
            stage_dir = Path(tempfile.mkdtemp(prefix="handoff-", dir=directory))
        finally:
            signal.pthread_sigmask(signal.SIG_SETMASK, mask)
        stage = stage_dir / "kitsune"
        shutil.copyfile(executable, stage)
        stage.chmod(0o700)
        dev.sign(stage)
        stage.chmod(0o500)
        reconnect = shlex.join(["env", "-u", "KITSUNE_CLIENT_SOCKET_PATH",
                                f"KITSUNE_SOCKET_PATH={socket}", str(stage), "client"])
        receipt = stage_dir / "receipt.json"
        receipt.write_text(json.dumps({
            "executable": str(stage), "source_api_socket": socket,
            "reconnect_command": reconnect,
            "status": "prepared; verify handoff outcome independently",
            "cleanup": "After verifying no server uses it, restore owner write permission on this directory and remove only it.",
        }, indent=2) + "\n")
        receipt.chmod(0o400)
        stage_dir.chmod(0o500)
        command = [str(stage), "server", "live-handoff", "--import-exe", str(stage), *extra]
        env = os.environ.copy()
        env["KITSUNE_SOCKET_PATH"] = socket
        # Print before the request: detaching clients can hide subsequent output.
        print(f"Retained executable: {stage}", file=sys.stderr, flush=True)
        print(f"Source routing receipt: {receipt}", file=sys.stderr, flush=True)
        print(f"Reconnect (connect-only, no autostart): {reconnect}", file=sys.stderr, flush=True)
        print("The source API override selects its client socket, ahead of inherited session defaults. "
              "Do not add --session. Clients do not reconnect automatically.", file=sys.stderr, flush=True)
        print(f"+ {shlex.join(command)}", file=sys.stderr, flush=True)
        # Conservatively retain across the spawn/signal window as well as CLI errors.
        attempted = True
        with dev.child(command, env=env) as process:
            result = process.wait(timeout=args.timeout)
        if result:
            raise subprocess.CalledProcessError(result, command)
        print(f"Handoff succeeded. Retained executable: {stage}", flush=True)
        return 0
    except subprocess.CalledProcessError as error:
        print(f"error: {error}", file=sys.stderr)
        return error.returncode if error.returncode > 0 else 128 - error.returncode
    except (OSError, RuntimeError, subprocess.TimeoutExpired) as error:
        print(f"error: {error}", file=sys.stderr)
        return 1
    finally:
        try:
            if stage_dir is not None:
                if attempted:
                    print(f"Stage retained: {stage_dir}/kitsune. If completion was not confirmed, ownership is unknown. "
                          "Do not retry blindly. After verifying no server uses it, restore owner write permission "
                          "on this stage directory and remove only it.",
                          file=sys.stderr, flush=True)
                else:
                    stage_dir.chmod(0o700)
                    shutil.rmtree(stage_dir)
        finally:
            for sig, handler in previous.items():
                signal.signal(sig, handler)


if __name__ == "__main__":
    sys.exit(main())
