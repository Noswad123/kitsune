use super::*;
use crate::ghostty::{RenderState, RowCells, RowIterator, Terminal};
use crate::protocol::CellData;

fn frame(tick: usize) -> FrameData {
    let mut frame = FrameData {
        width: 12,
        height: 3,
        cells: vec![
            CellData {
                symbol: " ".into(),
                fg: 0,
                bg: 0,
                modifier: 0,
                skip: false,
                hyperlink: None,
            };
            36
        ],
        cursor: Some(CursorState {
            x: (tick % 12) as u16,
            y: 2,
            visible: !tick.is_multiple_of(3),
            shape: (tick % 7) as u8,
        }),
        hyperlinks: vec![format!("https://example.com/{}", tick % 2)],
        graphics: Vec::new(),
    };
    frame.cells[0].symbol = (tick % 10).to_string();
    frame.cells[0].fg = 0x02ff8040;
    frame.cells[0].modifier = if tick.is_multiple_of(2) { 1 } else { 4 };
    frame.cells[0].hyperlink = Some(0);
    frame.cells[2].symbol = if tick.is_multiple_of(2) {
        "\u{754c}"
    } else {
        "W"
    }
    .into();
    frame.cells[3].symbol = if tick.is_multiple_of(2) { " " } else { "x" }.into();
    frame.cells[14].bg = 0x02004080;
    frame.cells[14].symbol = if tick.is_multiple_of(3) { "B" } else { " " }.into();
    frame
}

fn terminal(prepared: &PreparedRender) -> &TerminalFrame {
    match prepared.message() {
        ServerMessage::Terminal(frame) => frame,
        _ => panic!("expected terminal frame"),
    }
}

fn commit(state: &mut ClientRenderState, frame: FrameData) -> TerminalFrame {
    let prepared = state.prepare_frame(frame).unwrap();
    let message = terminal(&prepared).clone();
    state.commit_sent_frame(prepared);
    message
}

fn filled_chain() -> ClientRenderState {
    let mut state = ClientRenderState::new(RenderEncoding::TerminalAnsi);
    for tick in 0..TERMINAL_REPLAY_MAX_FRAMES {
        let sent = commit(&mut state, frame(tick));
        assert_eq!(sent.full, tick == 0);
    }
    state
}

#[test]
fn terminal_replay_exact_count_boundary() {
    let mut state = ClientRenderState::new(RenderEncoding::TerminalAnsi);
    let mut bytes = 0;
    for tick in 0..TERMINAL_REPLAY_MAX_FRAMES {
        let sent = commit(&mut state, frame(tick));
        bytes += sent.bytes.len();
        assert_eq!(sent.full, tick == 0);
        assert_eq!(state.terminal_replay_chain(), Some((tick + 1, bytes)));
    }
    let sent = commit(&mut state, frame(TERMINAL_REPLAY_MAX_FRAMES));
    assert!(sent.full);
    assert_eq!(sent.seq, 129);
    assert_eq!(state.terminal_replay_chain(), Some((1, sent.bytes.len())));
}

#[test]
fn terminal_replay_byte_boundary_includes_final_graphics() {
    for excess in [-1isize, 0, 1] {
        let mut first = frame(0);
        let mut next = frame(1);
        next.graphics = b"\x1b_Ga=d,d=A\x1b\\".to_vec();
        let mut encoder = BlitEncoder::new();
        let initial = encoder.encode(&first, false);
        let initial_len = initial.bytes.len();
        encoder.commit(first.clone(), initial);
        let mut candidate = encoder.encode(&next, false);
        assert!(!candidate.full);
        insert_graphics_before_sync_end(&mut candidate.bytes, &next.graphics);
        let target = TERMINAL_REPLAY_MAX_BYTES
            .checked_add_signed(excess)
            .unwrap();
        first.graphics = vec![0; target - initial_len - candidate.bytes.len()];

        let mut state = ClientRenderState::new(RenderEncoding::TerminalAnsi);
        let baseline = commit(&mut state, first.clone());
        assert_eq!(baseline.bytes.len() + candidate.bytes.len(), target);
        let before = state.terminal_replay_chain();
        let dropped = state.prepare_frame(next.clone()).unwrap();
        let retry_bytes = terminal(&dropped).bytes.clone();
        drop(dropped);
        assert_eq!(state.terminal_replay_chain(), before);
        assert_eq!(state.terminal_seq(), Some(1));
        assert_eq!(state.last_frame(), Some(&first));
        let prepared = state.prepare_frame(next.clone()).unwrap();
        let sent = terminal(&prepared);
        assert_eq!(sent.bytes, retry_bytes);
        assert_eq!(sent.full, excess > 0);
        if excess <= 0 {
            assert_eq!(sent.bytes, candidate.bytes);
        } else {
            let mut expected = encoder.encode(&next, true);
            insert_graphics_before_sync_end(&mut expected.bytes, &next.graphics);
            assert_eq!(sent.bytes, expected.bytes);
        }
        let sent_len = sent.bytes.len();
        state.commit_sent_frame(prepared);
        assert_eq!(
            state.terminal_replay_chain(),
            Some(if excess > 0 {
                (1, sent_len)
            } else {
                (2, target)
            })
        );
    }
}

#[test]
fn terminal_replay_graphics_once_before_sync_end() {
    let mut state = filled_chain();
    let mut next = frame(128);
    next.graphics = b"\x1b_Ga=d,d=A\x1b\\".to_vec();
    let prepared = state.prepare_frame(next.clone()).unwrap();
    let sent = terminal(&prepared);
    assert!(sent.full);
    assert_eq!(
        sent.bytes
            .windows(next.graphics.len())
            .filter(|w| *w == next.graphics)
            .count(),
        1
    );
    let end = crate::protocol::render_ansi::final_sync_output_end(&sent.bytes).unwrap();
    assert_eq!(&sent.bytes[end - next.graphics.len()..end], next.graphics);
}

#[test]
fn terminal_replay_unchanged_skip_precedes_exhausted_budget() {
    let mut state = filled_chain();
    let before = state.terminal_replay_chain();
    let seq = state.terminal_seq();
    assert!(state.prepare_frame(frame(127)).is_none());
    assert_eq!(state.terminal_replay_chain(), before);
    assert_eq!(state.terminal_seq(), seq);

    let mut oversized = frame(0);
    oversized.graphics = vec![0; TERMINAL_REPLAY_MAX_BYTES];
    let mut state = ClientRenderState::new(RenderEncoding::TerminalAnsi);
    commit(&mut state, oversized.clone());
    assert!(state.terminal_replay_chain().unwrap().1 > TERMINAL_REPLAY_MAX_BYTES);
    assert!(state.prepare_frame(oversized).is_none());
    assert!(commit(&mut state, frame(1)).full);
}

#[test]
fn terminal_replay_prepare_drop_is_transactional_at_keyframe() {
    let mut state = filled_chain();
    let before = state.terminal_replay_chain();
    let seq = state.terminal_seq();
    let next = frame(128);
    let first = state.prepare_frame(next.clone()).unwrap();
    let expected = terminal(&first).clone();
    assert!(expected.full);
    drop(first);
    assert_eq!(state.terminal_replay_chain(), before);
    assert_eq!(state.terminal_seq(), seq);
    assert_eq!(state.last_frame(), Some(&frame(127)));
    assert!(state.prepare_frame(frame(127)).is_none());
    let retry = state.prepare_frame(next).unwrap();
    assert_eq!(terminal(&retry), &expected);
    state.commit_sent_frame(retry);
    assert_eq!(state.terminal_seq(), Some(129));
    assert_eq!(
        state.terminal_replay_chain(),
        Some((1, expected.bytes.len()))
    );
}

#[test]
fn terminal_replay_clients_and_semantic_state_are_independent() {
    let mut due = filled_chain();
    let mut other = ClientRenderState::new(RenderEncoding::TerminalAnsi);
    commit(&mut other, frame(127));
    assert!(commit(&mut due, frame(128)).full);
    assert!(!commit(&mut other, frame(128)).full);
    assert_eq!(other.terminal_seq(), Some(2));
    assert_eq!(other.terminal_replay_chain().unwrap().0, 2);

    let mut semantic = ClientRenderState::new(RenderEncoding::SemanticFrame);
    for tick in 0..=1024 {
        let current = frame(tick);
        let prepared = semantic.prepare_frame(current.clone()).unwrap();
        assert!(matches!(prepared.message(), ServerMessage::Frame(f) if f == &current));
        semantic.commit_sent_frame(prepared);
        assert!(semantic.prepare_frame(current).is_none());
    }
    assert_eq!(semantic.terminal_replay_chain(), None);
    assert_eq!(semantic.terminal_seq(), None);
}

#[test]
fn terminal_replay_reset_repaint_and_geometry_restart_chain() {
    let mut state = filled_chain();
    state.reset_baseline();
    assert_eq!(state.terminal_replay_chain(), Some((0, 0)));
    assert_eq!(state.terminal_seq(), Some(128));
    let initial = commit(&mut state, frame(127));
    assert!(initial.full);
    assert_eq!(
        state.terminal_replay_chain(),
        Some((1, initial.bytes.len()))
    );
    commit(&mut state, frame(128));
    state.request_repaint();
    let before = state.terminal_replay_chain();
    let prepared = state.prepare_frame(frame(128)).unwrap();
    let expected = terminal(&prepared).clone();
    assert!(expected.full);
    drop(prepared);
    assert_eq!(state.terminal_replay_chain(), before);
    let repaint = commit(&mut state, frame(128));
    assert_eq!(repaint, expected);
    assert_eq!(
        state.terminal_replay_chain(),
        Some((1, repaint.bytes.len()))
    );
    assert!(state.prepare_frame(frame(128)).is_none());

    let mut resized = frame(129);
    resized.width = 9;
    resized.height = 4;
    let geometry = commit(&mut state, resized);
    assert!(geometry.full);
    assert_eq!(
        state.terminal_replay_chain(),
        Some((1, geometry.bytes.len()))
    );
    assert_eq!(state.terminal_seq(), Some(132));
}

#[derive(Debug, PartialEq, Eq)]
struct Snapshot {
    cells: Vec<(
        String,
        crate::ghostty::CellStyle,
        crate::ghostty::CellWide,
        Option<String>,
    )>,
    cursor: Option<crate::ghostty::CursorViewport>,
    visible: bool,
    blinking: bool,
    shape: crate::ghostty::CursorVisualStyle,
}

fn snapshot(terminal: &Terminal) -> Snapshot {
    let mut render = RenderState::new().unwrap();
    render.update(terminal).unwrap();
    let mut iterator = RowIterator::new().unwrap();
    let mut rows = render.populate_row_iterator(&mut iterator).unwrap();
    let mut row_cells = RowCells::new().unwrap();
    let mut result = Vec::new();
    let mut y = 0;
    while rows.next() {
        let mut cells = rows.populate_cells(&mut row_cells).unwrap();
        let mut x = 0;
        while cells.next() {
            let basic = cells.basic_data().unwrap();
            result.push((
                cells.grapheme_text().unwrap(),
                basic.style,
                basic.wide,
                terminal.viewport_hyperlink_uri(x, y).unwrap(),
            ));
            x += 1;
        }
        y += 1;
    }
    Snapshot {
        cells: result,
        cursor: render.cursor_viewport().unwrap(),
        visible: render.cursor_visible().unwrap(),
        blinking: render.cursor_blinking().unwrap(),
        shape: render.cursor_visual_style().unwrap(),
    }
}

#[test]
fn terminal_replay_1025_frames_each_keyframe_replays_in_fresh_ghostty() {
    let mut state = ClientRenderState::new(RenderEncoding::TerminalAnsi);
    let mut continuous = Terminal::new(12, 3, 0).unwrap();
    let mut replay = Terminal::new(12, 3, 0).unwrap();
    let mut full_count = 0;
    for tick in 0..=1024 {
        let current = frame(tick);
        let sent = commit(&mut state, current.clone());
        assert_eq!(sent.seq, tick as u64 + 1);
        assert_eq!(sent.full, tick % TERMINAL_REPLAY_MAX_FRAMES == 0);
        continuous.write(&sent.bytes);
        if sent.full {
            replay = Terminal::new(12, 3, 0).unwrap();
            full_count += 1;
        }
        replay.write(&sent.bytes);
        let mut oracle = Terminal::new(12, 3, 0).unwrap();
        oracle.write(&BlitEncoder::new().encode(&current, true).bytes);
        let expected = snapshot(&oracle);
        assert_eq!(expected.cells.len(), 36);
        assert_eq!(expected.cells[0].0, (tick % 10).to_string());
        assert_eq!(
            expected.cells[0].3.as_deref(),
            Some(current.hyperlinks[0].as_str())
        );
        assert_eq!(expected.cells[0].1.bold, tick % 2 == 0);
        assert_eq!(expected.cells[0].1.italic, tick % 2 != 0);
        assert_eq!(
            expected.cells[0].1.fg_color,
            Some(crate::ghostty::CellColor::Rgb(crate::ghostty::RgbColor {
                r: 255,
                g: 128,
                b: 64,
            }))
        );
        assert_eq!(
            expected.cells[14].1.bg_color,
            Some(crate::ghostty::CellColor::Rgb(crate::ghostty::RgbColor {
                r: 0,
                g: 64,
                b: 128,
            }))
        );
        assert_eq!(expected.cells[2].0, current.cells[2].symbol);
        assert_eq!(expected.visible, current.cursor.as_ref().unwrap().visible);
        assert_eq!(snapshot(&continuous), expected, "continuous frame {tick}");
        assert_eq!(snapshot(&replay), expected, "replay frame {tick}");
    }
    assert_eq!(full_count, 9);
}
