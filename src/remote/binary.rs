//! Noninteractive discovery for the default executable, inside the SSH command.

// Walk PATH without word splitting/globbing or command lookup (which can select
// functions). Each candidate must be an executable file, not just a directory.
const RESOLVE: &str = r#"remaining=${PATH-}
while :; do
    directory=${remaining%%:*}
    candidate=${directory:-.}/kitsune
    case $candidate in /*) ;; *) candidate=./$candidate ;; esac
    if [ -f "$candidate" ] && [ -x "$candidate" ]; then
        exec "$candidate" "$@"
        exit 127
    fi
    case $remaining in
        *:*) remaining=${remaining#*:} ;;
        *) break ;;
    esac
done
for candidate in \
    "${HOME:+$HOME/.local/bin/kitsune}" \
    /home/linuxbrew/.linuxbrew/bin/kitsune \
    /opt/homebrew/bin/kitsune \
    /usr/local/bin/kitsune \
    "${HOME:+$HOME/.nix-profile/bin/kitsune}" \
    "${USER:+/etc/profiles/per-user/$USER/bin/kitsune}" \
    /nix/var/nix/profiles/default/bin/kitsune \
    /run/current-system/sw/bin/kitsune
do
    case $candidate in ''|/*) ;; *) candidate=./$candidate ;; esac
    if [ -f "$candidate" ] && [ -x "$candidate" ]; then
        exec "$candidate" "$@"
        exit 127
    fi
done
printf '%s\n' 'kitsune: remote executable not found in PATH or known install locations; set an explicit remote binary path' >&2
exit 127
"#;

pub(super) fn append_command(argv: &mut Vec<String>, binary: &str) {
    if binary == "kitsune" {
        argv.extend([
            "/bin/sh".to_owned(),
            "-c".to_owned(),
            RESOLVE.to_owned(),
            "kitsune-resolver".to_owned(),
        ]);
    } else {
        argv.push(binary.to_owned());
    }
}
