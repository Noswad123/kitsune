use std::io;

use crossterm::event::{
    DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste,
    EnableFocusChange, EnableMouseCapture,
};
#[cfg(not(windows))]
use crossterm::event::{PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags};
use crossterm::execute;

const NESTED_KITSUNE_MESSAGES: [&str; 6] = [
    "inception detected. we need to go deeper... said no one ever.",
    "recursion is a pathway to many abilities some consider to be... unnatural.",
    "you were so preoccupied with whether you could, you didn't stop to think if you should. — dr. malcolm",
    "recursive kitsuning is disabled. somewhere, a call stack breathes a sigh of relief.",
    "recursive descent denied. there is, in fact, such a thing as too much kitsune.",
    "recursion detected. base case not found. aborting.",
];

#[cfg(not(windows))]
fn push_keyboard_enhancement_flags() -> io::Result<()> {
    execute!(
        io::stdout(),
        PushKeyboardEnhancementFlags(crate::input::ime_compatible_keyboard_enhancement_flags())
    )
}

#[cfg(windows)]
fn push_keyboard_enhancement_flags() -> io::Result<()> {
    Ok(())
}

#[cfg(not(windows))]
fn pop_keyboard_enhancement_flags() -> io::Result<()> {
    execute!(io::stdout(), PopKeyboardEnhancementFlags)
}

#[cfg(windows)]
fn pop_keyboard_enhancement_flags() -> io::Result<()> {
    Ok(())
}

fn set_host_color_scheme_reports(enabled: bool) -> io::Result<()> {
    use std::io::Write;

    let sequence = if enabled {
        crate::terminal_theme::HOST_COLOR_SCHEME_REPORT_ENABLE_SEQUENCE
    } else {
        crate::terminal_theme::HOST_COLOR_SCHEME_REPORT_DISABLE_SEQUENCE
    };
    io::stdout().write_all(sequence.as_bytes())?;
    io::stdout().flush()
}

mod agent_resume;
mod annotations;
mod api;
mod app;
mod build_info;
mod cli;
mod client;
mod config;
mod detect;
mod events;
mod ghostty;
mod handoff_runtime;
mod input;
mod integration;
mod integration_views;
mod ipc;
mod kitty_graphics;
mod layout;
mod logging;
mod metadata_tokens;
mod noninteractive_process;
mod pane;
mod persist;
mod platform;
mod popup_size;
mod product;
mod product_announcements;
mod protocol;
mod pty;
mod raw_input;
mod release_notes;
mod remote;
mod render_prof;
mod selection;
mod server;
mod session;
mod sound;
mod terminal;
mod terminal_modes;
mod terminal_notify;
mod terminal_theme;
mod ui;
mod version;
mod workspace;
mod worktree;

fn init_logging() {
    crate::logging::init_file_logging(crate::product::LOG_FILE_NAME);
}

const DEFAULT_CONFIG: &str = r##"# kitsune configuration
# Place this file at ~/.config/kitsune/config.toml

# Show first-run notification setup on startup.
# Missing also shows onboarding; set false after you've chosen.
# onboarding = true

[theme]
# Built-in themes: catppuccin, terminal, tokyo-night, dracula, nord,
#                  gruvbox, one-dark, solarized, kanagawa, rose-pine,
#                  vesper
# name = "catppuccin"

# Follow host terminal light/dark appearance and switch Kitsune UI themes.
# Existing manual behavior is unchanged unless this is true.
# auto_switch = false
# dark_name = "catppuccin"
# light_name = "catppuccin-latte"

# Override individual color tokens on top of the base theme.
# Accepts: hex (#rrggbb), named colors, rgb(r,g,b), or panel_bg = "reset"
# [theme.custom]
# panel_bg = "reset"
# accent = "#f5c2e7"
# red = "#ff6188"
# green = "#a6e3a1"
# pane_border_active = "#b4befe"
# pane_border_inactive = "#6c7086"

# Keep one config in Git, with pane-border colors selected by the local OS hostname.
# Full hostname wins, then short hostname; matching is ASCII case-insensitive.
# Overrides affect pane borders/titles (including popup panes), not other accents.
# [theme.hosts.bumblebee]
# pane_border_active = "#FFD700"
# pane_border_inactive = "#807000"
# [theme.hosts.megatron]
# pane_border_active = "#FF4040"
# pane_border_inactive = "#802020"

[terminal]
# Executable used for new interactive panes.
# Empty means $SHELL, then /bin/sh.
# default_shell = ""

# Startup mode for new interactive pane shells: "auto", "login", or "non_login".
# "auto" uses login shells on macOS and keeps the current behavior elsewhere.
# shell_mode = "auto"

# CWD policy for new panes, tabs, and workspaces when no explicit --cwd is provided.
# Use "follow" to inherit the source pane/workspace, "home" for $HOME,
# "current" for Kitsune's process directory, or a fixed path such as "~/Projects".
# new_cwd = "follow"

[keys]
# Prefix key to enter prefix mode (default: "ctrl+b")
# Examples: "ctrl+b", "f12", "esc", "-"
# Action bindings use explicit syntax: "prefix+n" requires the prefix;
# "ctrl+alt+n" is a direct terminal-mode shortcut.
# Accepted key syntax: plain keys, ctrl/shift/alt/cmd/super modifiers, and special keys like enter/tab/esc/left/right/up/down.
# Named punctuation such as minus, comma, ampersand, plus, and backtick is also accepted.
# Most reliable direct bindings are ctrl+letter, function keys, and explicit modified chords.
# alt+..., cmd/super, and punctuation-with-modifiers may depend on your terminal/tmux setup.
# prefix = "ctrl+b"

# Prefix-mode actions
# help = "prefix+?"
# settings = "prefix+s"
# detach = "prefix+q"
# reload_config = "prefix+shift+r"
# open_notification_target = "prefix+o"
# workspace_picker = "prefix+i"
# goto = "prefix+g"
# agent_selector = "prefix+a"
# new_workspace = "prefix+shift+n"
# new_worktree = "prefix+shift+g"
# open_worktree = ""    # optional, unset by default
# remove_worktree = ""  # optional, unset by default; opens confirmation
# rename_workspace = "prefix+shift+w"
# close_workspace = "prefix+shift+d"
# session_recall = "prefix+shift+s"
# connect_machine = "prefix+shift+c"
# Managed content only: one direct modified chord, no timeout. Esc leaves outer
# controls; pressing the chord again sends that press literally and leaves.
# ctrl+_ is a legacy alias of ctrl+/ only for this managed reservation.
# outer_control = "ctrl+/"
# previous_workspace = "" # optional, unset by default
# next_workspace = ""     # optional, unset by default
# previous_agent = ""     # optional, unset by default
# next_agent = ""         # optional, unset by default
# focus_agent = ""        # optional indexed binding, e.g. "prefix+alt+1..9"
# remote_image_paste = "ctrl+v" # only active in kitsune --remote; empty disables raw-key image paste
# new_tab = "prefix+c"
# rename_tab = "prefix+shift+t"
# previous_tab = "prefix+p"
# next_tab = "prefix+n"
# switch_tab = "prefix+1..9"
# switch_workspace = ""   # optional indexed binding, e.g. "prefix+shift+1..9"
# close_tab = "prefix+shift+x"
# rename_pane = "prefix+shift+p"
# edit_scrollback = "prefix+e"
# focus_pane_left = "prefix+h"
# focus_pane_down = "prefix+j"
# focus_pane_up = "prefix+k"
# focus_pane_right = "prefix+l"
# cycle_pane_next = "prefix+tab"
# cycle_pane_previous = "prefix+shift+tab"
# last_pane = ""          # optional, unset by default; bind e.g. "prefix+tab" for global back-and-forth
# split_vertical = "prefix+v"
# split_horizontal = "prefix+minus"
# close_pane = "prefix+x"
# zoom = "prefix+z"       # legacy alias: fullscreen
# resize_mode = "prefix+r"
# toggle_sidebar = "prefix+b"

# Navigate-mode movement. These local shortcuts win while navigate mode is open.
# They are independent from focus_pane_*. Do not include prefix+, esc, enter, tab, or 1..9 here.
# navigate_workspace_up = "up"
# navigate_workspace_down = "down"
# navigate_pane_left = "h"      # left arrow always focuses the pane to the left
# navigate_pane_down = "j"
# navigate_pane_up = "k"
# navigate_pane_right = "l"     # right arrow always focuses the pane to the right

# Custom commands use the same binding syntax.
# type = "shell" runs detached in the background.
# type = "pane" opens a temporary pane and closes it when the command exits.
# type = "popup" opens a session-modal terminal without changing the tab layout.
# Popup width and height accept terminal cells or percentages such as "80%".
# On Windows, command strings run through cmd.exe /d /c.
# [[keys.command]]
# key = "prefix+alt+g"
# type = "popup"
# command = "lazygit"
# width = "80%"
# height = "80%"

# Legacy indexed shortcut config is still parsed for compatibility.
# Prefer switch_tab, switch_workspace, and focus_agent for new configs.
# [keys.indexed]
# tabs = ""       # e.g. "ctrl" makes ctrl+1..9 switch tabs directly
# workspaces = "" # e.g. "ctrl+shift" makes ctrl+shift+1..9 switch workspaces directly
# agents = ""     # e.g. "alt" makes alt+1..9 focus agent rows directly

# [worktrees]
# Empty creates new checkouts next to the source checkout, for example
# /repo/kitsune -> /repo/kitsune-feature-branch. Set a directory to centralize
# checkouts under <directory>/<repo>/<branch-slug> instead.
# directory = ""

[ui]
# Sidebar width (auto-scaled based on workspace names, this sets the default)
# sidebar_width = 26

# Minimum sidebar width when expanded (columns)
# sidebar_min_width = 18

# Maximum sidebar width when expanded (columns)
# sidebar_max_width = 36

# Start with the sidebar collapsed. Changes take effect on the next launch.
# sidebar_start_collapsed = false

# Collapsed sidebar presentation: "compact" keeps the narrow status rail, "hidden" uses zero width.
# sidebar_collapsed_mode = "compact"

# Terminal width at or below which Kitsune uses the mobile single-column layout.
# Increase this for foldables, tablets, or wide phone terminals.
# mobile_width_threshold = 64

# Capture mouse input for Kitsune's mouse UI.
# Set false to let the terminal handle normal clicks, such as Cmd-clicking URLs.
# Pane apps like lazygit and btop can still receive mouse when they request it.
# mouse_capture = true

# Automatically copy text selected with the mouse.
# Set false to retain drag or double-click word selection until Ctrl+C,
# or Cmd+C when the host forwards it, copies and clears it.
# copy_on_select = true

# Host cursor policy: "auto", "native", or "drawn".
# "auto" draws Kitsune's own cursor on native Windows builds and WSL to avoid ConPTY cursor flicker, and uses the native terminal cursor elsewhere.
# "native" always uses the outer terminal cursor. "drawn" always draws Kitsune's cursor as terminal cell content.
# host_cursor = "auto"

# Optional modifier that forwards right-click hold/drag gestures to pane apps instead of opening Kitsune's pane menu.
# Empty/off disables this. Shift is intentionally unsupported because terminals commonly reserve Shift+mouse.
# right_click_passthrough_modifier = ""

# Force a full redraw when the outer terminal regains focus.
# Set false to reduce visible flashing when switching back to Kitsune.
# Trade-off: rare host terminal surface corruption may persist until the next full redraw.
# redraw_on_focus_gained = true

# Pane scrollback lines to scroll per mouse wheel notch.
# mouse_scroll_lines = 3

# Ask for confirmation before closing a workspace
# confirm_close = true

# Ask for a tab name before creating a new tab.
# Set false to create tabs immediately with generated names.
# prompt_new_tab_name = true

# Ask for a workspace name before interactive creation.
# prompt_new_workspace_name = false

# Draw borders around split panes.
# pane_borders = true

# Keep split panes visually separated instead of sharing divider borders.
# pane_gaps = true

# Show detected/reported agent labels in split pane borders when no manual pane name is set.
# show_agent_labels_on_pane_borders = false

# Hide the tab row when a workspace has exactly one tab.
# New tabs can still be created with the configured keybinding.
# hide_tab_bar_when_single_tab = false

# Agent panel ordering: "spaces" (grouped by space) or "priority" (attention queue).
# "workspaces" is accepted as an alias for "spaces".
# agent_panel_sort = "spaces"

# Expanded agent rows. Built-ins are state_icon, state_text, workspace, tab, pane, agent,
# terminal_title, and terminal_title_stripped.
# Custom values reported through pane metadata use a $name token.
# A token occurrence may be styled with { token = "workspace", fg = "#89b4fa", bold = true, dim = false }.
# Omitted style fields preserve the contextual default.
# [ui.sidebar.agents]
# Blank rows between agent entries. Set to 1 to restore the previous spacing.
# row_gap = 0
# rows = [["state_icon", "pane"], ["agent"]]
# Optional canonical agent IDs replace the default rows for matching agents.
# [ui.sidebar.agents.rows_by_agent]
# claude = [["state_icon", "pane"], ["terminal_title_stripped"], ["agent"]]

# Expanded space rows. Built-ins are state_icon, state_text, workspace, branch, and git_status.
# Custom values reported through workspace metadata use a $name token, for example $jj_status.
# Inline token styles accept strict #RGB/#RRGGBB foregrounds plus bold and dim booleans.
# [ui.sidebar.spaces]
# Blank rows between space entries. Set to 1 to restore the previous spacing.
# row_gap = 0
# rows = [["state_icon", "workspace"], ["git_status"]]
# Add a "branch" token explicitly if you want branch names alongside workspace names.

# Accent color for highlights, borders, and navigation UI.
# Accepts: hex (#89b4fa), named colors (cyan, blue, magenta), or rgb(r,g,b)
# accent = "cyan"

# Background notification popup delivery
[ui.toast]
# off = disable pop-up notifications
# kitsune = show in-app toasts
# terminal = ask the outer terminal to show a desktop notification
# system = ask the OS notification service directly
# delivery = "off"
# delay_seconds = 1

[ui.toast.kitsune]
# position = "bottom-right"

[ui.toast.clipboard]
# enabled = true
# position = "bottom-center"

# Play sounds when agents change state in background workspaces
[ui.sound]
# enabled = true
# Optional custom mp3 sound files. Relative paths are resolved from this config file's directory.
# path = "sounds/notification.mp3"   # one mp3 file for all sound notifications
# done_path = "sounds/done.mp3"      # overrides only finished notifications
# request_path = "sounds/request.mp3" # overrides only needs-attention notifications

# Per-agent overrides: default | on | off
# By default, droid is muted.
# [ui.sound.agents]
# droid = "off"

[session]
# Automatic agent resume is retired. Saved session references are history only.

[remote]
# Whether Kitsune manages the ssh config used for `kitsune --remote`.
# When true (default), Kitsune runs remote ssh through a generated config that
# includes your ~/.ssh/config first and adds ServerAliveInterval/
# ServerAliveCountMax as fallbacks (so any keepalive values you set yourself
# still win) to survive idle network/NAT timeouts. Kitsune also uses a private
# per-attach OpenSSH control socket to reuse the first authenticated connection.
# Set false to run plain ssh against your ssh config unchanged — this does not
# force keepalive or multiplexing off, it only stops Kitsune from adding its own.
# manage_ssh_config = true

[experimental]
# Allow launching Kitsune from inside a Kitsune-managed pane.
# allow_nested = false
# Save recent pane screen history across full server restarts.
pane_history = false
# While prefix mode is active, temporarily switch the host input source to
# an ASCII-capable mode so prefix commands register even when an IME is
# active, then restore the previous input source when prefix mode exits. On
# macOS this selects the ASCII-capable keyboard layout; on Windows it toggles
# a Korean IME between Hangul and English (other IME languages are left
# unchanged). macOS and Windows only; best-effort. Default: false.
# switch_ascii_input_source_in_prefix = false
# Expose the focused pane's cursor to the outer terminal so macOS input
# methods keep tracking the candidate window when TUIs paint their own
# cursor (Claude Code, pi, codex). Trade-off: extra cursor visible for
# apps that hide it without painting a replacement (vim normal mode, etc.).
# reveal_hidden_cursor_for_cjk_ime = false
# The former cjk_ime_agents allow-list is retired and ignored. Only the
# explicit reveal_hidden_cursor_for_cjk_ime boolean enables cursor reveal.
# Cursor shape rendered when reveal_hidden_cursor_for_cjk_ime is true.
# Values: block, steady_block (default), underline, steady_underline, bar, steady_bar.
# cjk_ime_cursor_shape = "steady_block"

[advanced]
# Maximum scrollback buffer size in bytes retained per pane terminal.
# Matches Ghostty's default scrollback-limit behavior.
# scrollback_limit_bytes = 10000000
"##;

fn should_block_nested(config: &config::Config) -> bool {
    should_block_nested_for_env(
        config,
        std::env::var(crate::product::RUNTIME_ENV_VAR)
            .ok()
            .as_deref(),
    )
}

fn should_block_nested_for_env(config: &config::Config, kitsune_env: Option<&str>) -> bool {
    !config.experimental.allow_nested && kitsune_env == Some(crate::product::RUNTIME_ENV_VALUE)
}

fn random_nested_message() -> &'static str {
    use std::time::{SystemTime, UNIX_EPOCH};

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.subsec_nanos() as usize)
        .unwrap_or(0);
    let index = (nanos ^ (std::process::id() as usize)) % NESTED_KITSUNE_MESSAGES.len();
    NESTED_KITSUNE_MESSAGES[index]
}

fn exit_if_nested_disabled(config: &config::Config) {
    if should_block_nested(config) {
        eprintln!("\x1b[1merror:\x1b[0m nested kitsune is disabled by default.");
        eprintln!("see configuration if you want to enable it.");
        eprintln!();
        eprintln!("\x1b[2m\"{}\"\x1b[0m", random_nested_message());
        std::process::exit(1);
    }
}

fn validate_monolithic_integrations(config: &config::Config) -> io::Result<()> {
    if config.integrations.runtime.is_some()
        || config.integrations.implicit_coven()
        || config.integrations.external_agent_management_requested
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "--no-session does not support integrations.runtime or external agent management; use server/client mode (omit --no-session)",
        ));
    }
    Ok(())
}

fn validate_embedded_destination(
    parent_socket: Option<&std::path::Path>,
    target_socket: &std::path::Path,
) -> io::Result<()> {
    let Some(parent_socket) = parent_socket else {
        return Ok(());
    };
    let same_socket = parent_socket == target_socket
        || matches!(
            (parent_socket.canonicalize(), target_socket.canonicalize()),
            (Ok(parent), Ok(target)) if parent == target
        );
    if same_socket {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "cannot embed the containing Kitsune session into itself; select a different session",
        ));
    }
    Ok(())
}

fn main() -> io::Result<()> {
    let cli_name = crate::product::cli_name();
    let raw_args: Vec<String> = std::env::args().collect();
    match cli::maybe_run_remote(&raw_args)? {
        cli::CommandOutcome::Handled(code) => std::process::exit(code),
        cli::CommandOutcome::NotCli => {}
    }
    // Resolve the parent before --session changes routing. An explicit embedded
    // attachment may nest, but must not recursively display its own runtime.
    let parent_client_socket = (std::env::var(crate::product::RUNTIME_ENV_VAR)
        .ok()
        .as_deref()
        == Some(crate::product::RUNTIME_ENV_VALUE))
    .then(server::socket_paths::client_socket_path);
    // Validate hidden client options before global session extraction can mistake
    // a malformed fence value for a routing flag. Equals-form values stay opaque.
    let mut index = 1;
    while index < raw_args.len() {
        if raw_args[index] == "--session" {
            index += 2;
        } else if raw_args[index].starts_with("--session=") {
            index += 1;
        } else {
            break;
        }
    }
    if raw_args.get(index).map(String::as_str) == Some("client") {
        let mut client_args = Vec::new();
        index += 1;
        while index < raw_args.len() {
            let arg = &raw_args[index];
            if arg == "--session" {
                index += 2;
                continue;
            }
            if arg.starts_with("--session=") {
                index += 1;
                continue;
            }
            client_args.push(arg.clone());
            index += 1;
            if arg == "--expected-incarnation" {
                if let Some(value) = raw_args.get(index) {
                    client_args.push(value.clone());
                    index += 1;
                }
            }
        }
        if !matches!(client_args.as_slice(), [arg] if matches!(arg.as_str(), "--help" | "-h")) {
            if let Err(err) = client::parse_launch_options(&client_args) {
                eprintln!("error: {err}");
                std::process::exit(2);
            }
        }
    }
    let args = match session::configure_from_args(&raw_args) {
        Ok(args) => args,
        Err(err) => {
            eprintln!("error: {err}");
            eprintln!("run '{cli_name} --help' for usage");
            std::process::exit(2);
        }
    };
    if args.get(1).map(String::as_str) == Some("client-bridge") {
        let options = match client::bridge::parse_options(&args[2..]) {
            Ok(options) => options,
            Err(err) => {
                eprintln!("error: {err}");
                std::process::exit(2);
            }
        };
        validate_embedded_destination(
            parent_client_socket.as_deref(),
            &server::socket_paths::client_socket_path(),
        )?;
        return client::bridge::run(options);
    }
    let (args, remote_launch) = match remote::extract_remote_args(&args) {
        Ok(parsed) => parsed,
        Err(err) => {
            eprintln!("error: {err}");
            eprintln!("run '{cli_name} --help' for usage");
            std::process::exit(2);
        }
    };

    if remote_launch.is_some()
        && args.get(1).is_some()
        && !args.iter().any(|a| {
            matches!(
                a.as_str(),
                "--help" | "-h" | "--version" | "-V" | "--default-config"
            )
        })
    {
        eprintln!("error: --remote can only be used with the default launch command");
        eprintln!("run '{cli_name} --help' for usage");
        std::process::exit(2);
    }

    match cli::maybe_run(&args) {
        Ok(cli::CommandOutcome::Handled(code)) => std::process::exit(code),
        Ok(cli::CommandOutcome::NotCli) => {}
        Err(err) if cli::protocol_mismatch_was_reported(&err) => std::process::exit(1),
        Err(err) => return Err(err),
    }

    // Subcommands and flags (no TUI, no logging needed)
    if args.get(1).map(|s| s.as_str()) == Some("remote-client-bridge") {
        return remote::run_remote_client_bridge();
    }

    if args.get(1).map(|s| s.as_str()) == Some("server") {
        return server::headless::run_server();
    }

    // Hidden client mode: connect to an existing server's client socket.
    if args.get(1).map(|s| s.as_str()) == Some("client") {
        if matches!(args.get(2).map(String::as_str), Some("--help" | "-h")) && args.len() == 3 {
            println!("Usage: {cli_name} [--session <name>] client [--embedded [--expected-incarnation TOKEN]]");
            println!("Attach to an existing server; --embedded omits the sidebar and uses server keybindings.");
            println!("--expected-incarnation fences embedded admission to the selected owner; use =TOKEN for leading-dash tokens.");
            return Ok(());
        }
        let launch = match client::parse_launch_options(&args[2..]) {
            Ok(options) => options,
            Err(err) => {
                eprintln!("error: {err}");
                std::process::exit(2);
            }
        };
        if launch.mode == protocol::ClientLaunchMode::EmbeddedApp {
            validate_embedded_destination(
                parent_client_socket.as_deref(),
                &server::socket_paths::client_socket_path(),
            )?;
            return client::run_embedded_client(launch.expected_incarnation);
        }
        let loaded_config = config::Config::load();
        exit_if_nested_disabled(&loaded_config.config);
        return client::run_client();
    }

    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("{} — {}", crate::product::NAME, crate::product::DESCRIPTION);
        println!();
        println!("Usage: {cli_name} [options]");
        println!("       {cli_name} --session <name> [options]");
        println!("       {cli_name} --remote <ssh-target> [--session <name>]");
        println!("       {cli_name} session attach <name>");
        println!("       {cli_name} completion zsh");
        println!("       {cli_name} server stop");
        println!("       {cli_name} server reload-config");
        println!("       {cli_name} api <subcommand> ...");
        println!("       {cli_name} attachment <subcommand> ...");
        println!(
            "       {cli_name} remote describe <target> --session <name> [--binary <program>]"
        );
        println!("       {cli_name} remote focus-workspace <target> <workspace_id> --session <name> --expected-incarnation <token> [--binary <program>]");
        println!("       {cli_name} completion <shell>");
        println!("       {cli_name} config <subcommand> ...");
        println!("       {cli_name} workspace <subcommand> ...");
        println!("       {cli_name} worktree <subcommand> ...");
        println!("       {cli_name} tab <subcommand> ...");
        println!("       {cli_name} notification <subcommand> ...");
        println!("       {cli_name} agent <subcommand> ...");
        println!("       {cli_name} pane <subcommand> ...");
        println!("       {cli_name} session <subcommand> ...");
        println!("       {cli_name} integration <subcommand> ...");
        println!();
        println!("Common commands:");
        for (command, description) in [
            ("", "Launch or attach to the persistent session"),
            (
                "status [server|client]",
                "Show local client and running server status",
            ),
            ("completion zsh", "Generate shell completions for zsh"),
            ("server stop", "Stop the running server via the API socket"),
            (
                "server reload-config",
                "Reload config.toml in the running server",
            ),
            (
                "config reset-keys",
                "Back up config.toml and remove custom keybindings",
            ),
            (
                "api <subcommand>",
                "Inspect socket API metadata and live runtime state",
            ),
            (
                "workspace <subcommand>",
                "Workspace helpers over the socket API",
            ),
            (
                "worktree <subcommand>",
                "Git worktree helpers over the socket API",
            ),
            ("tab <subcommand>", "Tab helpers over the socket API"),
            (
                "notification <subcommand>",
                "Notification helpers over the socket API",
            ),
            (
                "agent <subcommand>",
                "Agent/terminal helpers over the socket API",
            ),
            (
                "pane <subcommand>",
                "Pane control helpers over the socket API",
            ),
            ("session <subcommand>", "Manage named persistent sessions"),
            (
                "attachment <subcommand>",
                "Manage remote attachments through the local server (JSON)",
            ),
            (
                "integration <subcommand>",
                "Manage built-in agent integrations",
            ),
        ] {
            let command = if command.is_empty() {
                cli_name.to_string()
            } else {
                format!("{cli_name} {command}")
            };
            println!("  {command:<32} {description}");
        }
        println!();
        println!("Advanced commands:");
        println!(
            "  {:<32} Run as headless server",
            format!("{cli_name} server")
        );
        println!(
            "  {:<32} Attach without a sidebar, using server keybindings",
            format!("{cli_name} client --embedded")
        );
        println!();
        println!("Options:");
        println!("  --no-session        Run monolithically (no server/client, escape hatch)");
        println!("  --session <name>    Use or create a named persistent session");
        println!("  --remote <target>   Attach through SSH to a remote Kitsune server");
        println!("  --remote-keybindings <local|server>");
        println!("                      Keybindings for --remote app attach (default: local)");
        println!("  --handoff           Opt into live handoff for remote attach");
        println!("  --default-config    Print default configuration and exit");
        println!("  --version, -V       Print version and exit");
        println!("  --help, -h          Show this help");
        println!();
        println!("Config: {}", config::config_path().display());
        println!("Logs:   {}", logging::help_log_paths_summary());
        println!(
            "Env:    {} overrides config file path",
            crate::config::CONFIG_PATH_ENV_VAR
        );
        return Ok(());
    }

    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("{cli_name} {}", crate::build_info::version());
        return Ok(());
    }

    if args.iter().any(|a| a == "--default-config") {
        print!("{DEFAULT_CONFIG}");
        return Ok(());
    }

    // Reject unknown flags
    let known_flags = [
        "--no-session",
        "--session",
        "--remote",
        "--remote-keybindings",
        "--version",
        "-V",
        "--default-config",
        "--help",
        "-h",
    ];
    for arg in &args[1..] {
        let arg_name = arg.split_once('=').map(|(name, _)| name).unwrap_or(arg);
        if arg.starts_with('-') && !known_flags.contains(&arg_name) {
            eprintln!("unknown option: {arg}");
            eprintln!("run '{cli_name} --help' for usage");
            std::process::exit(2);
        }
        if !arg.starts_with('-')
            && ![
                "server",
                "client",
                "client-bridge",
                "attachment",
                "remote-client-bridge",
                "status",
                "config",
                "workspace",
                "worktree",
                "pane",
                "session",
                "integration",
            ]
            .contains(&arg.as_str())
        {
            eprintln!("unknown command: {arg}");
            eprintln!("run '{cli_name} --help' for usage");
            std::process::exit(2);
        }
    }

    if let Some(remote_launch) = remote_launch {
        let remote_target = remote_launch.target.clone();
        if let Err(err) = remote::run_remote(remote_launch) {
            eprintln!("error: {err}");
            remote::print_remote_error_hint(&err, &remote_target);
            std::process::exit(1);
        }
        return Ok(());
    }

    let loaded_config = config::Config::load();
    exit_if_nested_disabled(&loaded_config.config);

    let no_session = args.iter().any(|a| a == "--no-session");

    // Auto-detect launch: when --no-session is NOT set, use server/client mode.
    // Check if a server is running, spawn one if needed, then attach as client.
    if !no_session {
        if let Err(err) = server::autodetect::auto_detect_launch() {
            eprintln!("{cli_name}: {err}");
            std::process::exit(1);
        }
        return Ok(());
    }

    // --- Monolithic mode (--no-session escape hatch) ---
    // This is the pre-mission single-process behavior.
    validate_monolithic_integrations(&loaded_config.config)?;

    init_logging();

    let (api_tx, api_rx) = tokio::sync::mpsc::unbounded_channel();
    let event_hub = api::EventHub::default();
    let _api_server = match api::start_server_with_capabilities(api_tx, event_hub.clone(), None) {
        Ok(server) => server,
        Err(err) if err.kind() == io::ErrorKind::AddrInUse => {
            eprintln!("error: kitsune is already running");
            eprintln!("socket: {}", api::socket_path().display());
            std::process::exit(1);
        }
        Err(err) => return Err(err),
    };

    let modify_other_keys_mode = crate::input::host_modify_other_keys_mode();

    let original_hook = std::panic::take_hook();
    let panic_resets_modify_other_keys = modify_other_keys_mode.is_some();
    std::panic::set_hook(Box::new(move |info| {
        tracing::error!("PANIC: {info}");
        if panic_resets_modify_other_keys {
            let _ = std::io::Write::write_all(&mut io::stdout(), b"\x1b[>4;0m");
        }
        let _ = crate::kitty_graphics::clear_all_host_graphics();
        let _ = execute!(
            io::stdout(),
            DisableFocusChange,
            DisableBracketedPaste,
            DisableMouseCapture
        );
        let _ = crate::terminal_modes::clear_host_mouse_reporting(&mut io::stdout());
        let _ = set_host_color_scheme_reports(false);
        let _ = pop_keyboard_enhancement_flags();
        ratatui::restore();
        original_hook(info);
    }));

    let config = &loaded_config.config;
    let config_diagnostic = config::config_diagnostic_summary(&loaded_config.diagnostics);
    logging::startup("app");

    // Background update check (non-blocking, best-effort)
    // Only checks for newer versions and notifies the TUI.
    // Skipped in --no-session mode (testing).

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("failed to create tokio runtime");

    let result = rt.block_on(async {
        let mut terminal = ratatui::init();
        crate::terminal_modes::clear_host_mouse_reporting(&mut io::stdout())?;
        if config.ui.mouse_capture {
            execute!(io::stdout(), EnableMouseCapture)?;
        } else {
            execute!(io::stdout(), DisableMouseCapture)?;
        }
        execute!(io::stdout(), EnableBracketedPaste, EnableFocusChange)?;
        set_host_color_scheme_reports(true)?;
        push_keyboard_enhancement_flags()?;

        // Some hosts do not honor Kitty keyboard enhancement pushes for
        // Shift+Enter. Enable xterm modifyOtherKeys only on hosts where we
        // know it is needed and parseable, so modified Enter stays distinct.
        if let Some(mode) = modify_other_keys_mode {
            use std::io::Write;
            std::io::stdout().write_all(mode.set_sequence())?;
            std::io::stdout().flush()?;
        }

        let mut app = app::App::new(
            config,
            true, // no_session — monolithic mode never saves/restores sessions
            config_diagnostic,
            api_rx,
            event_hub,
        );
        let result = app.run(&mut terminal).await;

        // Reset modifyOtherKeys if we enabled it.
        if modify_other_keys_mode.is_some() {
            use std::io::Write;
            std::io::stdout().write_all(b"\x1b[>4;0m")?;
            std::io::stdout().flush()?;
        }

        crate::kitty_graphics::clear_all_host_graphics()?;
        pop_keyboard_enhancement_flags()?;
        execute!(
            io::stdout(),
            DisableFocusChange,
            DisableBracketedPaste,
            DisableMouseCapture
        )?;
        crate::terminal_modes::clear_host_mouse_reporting(&mut io::stdout())?;
        set_host_color_scheme_reports(false)?;
        ratatui::restore();

        // Drop app (and all workspaces/panes) before runtime shuts down
        drop(app);

        result
    });

    // Shut down runtime immediately — kills lingering PTY reader/writer tasks
    rt.shutdown_timeout(std::time::Duration::from_millis(100));

    logging::shutdown("app");
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_destination_rejects_self_attachment_but_allows_other_sessions() {
        let parent = std::path::Path::new("/not-created/parent-client.sock");
        let other = std::path::Path::new("/not-created/other-client.sock");
        assert_eq!(
            validate_embedded_destination(Some(parent), parent)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
        assert!(validate_embedded_destination(Some(parent), other).is_ok());
        assert!(validate_embedded_destination(None, parent).is_ok());
    }

    #[test]
    fn monolithic_integrations_allow_default_and_presentation_only_sources() {
        assert!(validate_monolithic_integrations(&config::Config::default()).is_ok());
        let config = toml::from_str("[integrations]\nsources = ['external']\n").unwrap();
        assert!(validate_monolithic_integrations(&config).is_ok());
        let config = toml::from_str(
            "[integrations]\nsources = ['coven']\n[integrations.coven]\nauto_start = false",
        )
        .unwrap();
        assert!(validate_monolithic_integrations(&config).is_ok());
        let config = toml::from_str("[integrations]\nsources = ['coven']").unwrap();
        assert!(validate_monolithic_integrations(&config).is_err());
    }

    #[test]
    fn monolithic_integrations_refuse_runtime_with_or_without_external_ownership() {
        for external in [false, true] {
            let config = toml::from_str(&format!(
                "[integrations]\nsources = ['external']\n\
                 [integrations.runtime]\nsource = 'external'\n\
                 command = ['/not-executed/runtime']\n\
                 report_command = ['/not-executed/reporter']\n\
                 external_agent_management = {external}\n"
            ))
            .unwrap();
            let error = validate_monolithic_integrations(&config).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
            assert!(error.to_string().contains("omit --no-session"));
        }
    }

    #[test]
    fn monolithic_integrations_refuse_external_request_after_route_rejection() {
        let mut config = config::Config::default();
        config.integrations.external_agent_management_requested = true;
        assert!(config.integrations.runtime.is_none());
        let error = validate_monolithic_integrations(&config).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert!(error.to_string().contains("external agent management"));
    }

    #[test]
    fn nested_kitsune_blocks_when_env_is_set() {
        let config = config::Config::default();
        assert!(should_block_nested_for_env(
            &config,
            Some(crate::product::RUNTIME_ENV_VALUE)
        ));
    }

    #[test]
    fn nested_kitsune_does_not_block_when_allowed() {
        let config: config::Config =
            toml::from_str("[experimental]\nallow_nested = true\n").unwrap();
        assert!(!should_block_nested_for_env(
            &config,
            Some(crate::product::RUNTIME_ENV_VALUE)
        ));
    }

    #[test]
    fn nested_kitsune_does_not_block_without_env() {
        let config = config::Config::default();
        assert!(!should_block_nested_for_env(&config, None));
    }

    #[test]
    fn random_nested_message_comes_from_known_set() {
        let message = random_nested_message();
        assert!(NESTED_KITSUNE_MESSAGES.contains(&message));
    }

    #[test]
    fn nested_message_strings_no_longer_repeat_kitsune_prefix() {
        assert!(NESTED_KITSUNE_MESSAGES
            .iter()
            .all(|message| !message.starts_with("kitsune:")));
    }
}
