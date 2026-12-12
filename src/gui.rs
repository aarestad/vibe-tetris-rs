//! A gpui window that shows the game's terminal screen. The game runs on its own thread just as
//! it does in a terminal, drawing each frame off screen into a `SharedScreen`. The window paints
//! those cells as monospace text and sends its key events back in the terminal's form, so every
//! screen and rule works unchanged. Unlike most terminals, a window always reports key releases
//! and Shift and Ctrl alone.

use crate::shared_screen::{DEFAULT_SIZE, SharedScreen};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, ModifierKeyCode};
use gpui::{
    App, Bounds, Context, FocusHandle, Font, Hsla, KeyBinding, KeyDownEvent, KeyUpEvent, Keystroke,
    Modifiers, ModifiersChangedEvent, Pixels, Rgba, Size, StyledText, TextRun, TitlebarOptions,
    Window, WindowBounds, WindowOptions, actions, div, font, point, prelude::*, px, rgb, size,
};
use gpui_platform::application;
use ratatui::buffer::{Buffer, Cell};
use ratatui::style::{Color, Modifier};
use std::sync::mpsc::Sender;
use std::time::Duration;

#[cfg(target_os = "macos")]
const FONT_FAMILY: &str = "Menlo";
#[cfg(not(target_os = "macos"))]
const FONT_FAMILY: &str = "DejaVu Sans Mono";
const FONT_SIZE: f32 = 16.0;
/// Row height as a multiple of the font size, tight enough for box lines to nearly join.
const LINE_HEIGHT: f32 = 1.2;
/// How often the window looks for a new frame. Twice the game's frame rate, so no frame waits
/// long to be shown.
const FRAME_CHECK: Duration = Duration::from_millis(8);
/// Text color for cells that use the terminal's default.
const DEFAULT_FG: u32 = 0xe5e5e5;
/// Background for cells that use the terminal's default.
const DEFAULT_BG: u32 = 0x000000;
/// Width of the box lines the window draws for borders, before rounding to device pixels.
const BOX_LINE_WIDTH: f32 = 1.0;
/// Dim text keeps this much of its color.
const DIM_OPACITY: f32 = 0.6;
/// The 16 terminal colors: black, red, green, yellow, blue, magenta, cyan and gray, then their
/// bright forms.
const ANSI_COLORS: [u32; 16] = [
    0x000000, 0xcd3131, 0x0dbc79, 0xe5e510, 0x2472c8, 0xbc3fbc, 0x11a8cd, 0xe5e5e5, 0x666666,
    0xf14c4c, 0x23d18b, 0xf5f543, 0x3b8eea, 0xd670d6, 0x29b8db, 0xffffff,
];

actions!(tetris, [Quit]);

/// Opens the window and runs until it closes or the game ends. Key events go to `keys`, and
/// the frames the game publishes to `screen` are painted.
pub fn run(screen: SharedScreen, keys: Sender<Event>) {
    application().run(move |cx: &mut App| {
        cx.bind_keys([KeyBinding::new("cmd-q", Quit, None)]);
        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.on_window_closed(|cx, _| cx.quit()).detach();

        let cell = cell_size(cx);
        let (columns, rows) = DEFAULT_SIZE;
        let window_size = size(cell.width * columns as f32, cell.height * rows as f32);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                window_size,
                cx,
            ))),
            titlebar: Some(TitlebarOptions {
                title: Some("tetris-rs".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let opened = cx.open_window(options, move |window, cx| {
            cx.new(|cx| CellView::new(screen, keys, cell, window, cx))
        });
        cx.spawn(async move |cx| {
            if let Err(error) = opened.await {
                eprintln!("Could not open a window: {error:#}");
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
        cx.activate(true);
    });
}

/// The size of one terminal cell in the window's font.
fn cell_size(cx: &App) -> Size<Pixels> {
    let text = cx.text_system();
    let font_id = text.resolve_font(&font(FONT_FAMILY));
    let width = text
        .advance(font_id, px(FONT_SIZE), 'M')
        .map(|advance| advance.width)
        .unwrap_or(px(FONT_SIZE * 0.6));
    size(width, px((FONT_SIZE * LINE_HEIGHT).round()))
}

/// Paints the latest frame and passes keys to the game.
struct CellView {
    screen: SharedScreen,
    keys: Sender<Event>,
    focus: FocusHandle,
    cell: Size<Pixels>,
    /// Shift and Ctrl as last reported, to tell which one went down or came up.
    modifiers: Modifiers,
    /// The frame count last painted.
    painted: u64,
}

impl CellView {
    fn new(
        screen: SharedScreen,
        keys: Sender<Event>,
        cell: Size<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(FRAME_CHECK).await;
                if this.update(cx, |view, cx| view.check_screen(cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
        Self {
            screen,
            keys,
            focus,
            cell,
            modifiers: Modifiers::default(),
            painted: 0,
        }
    }

    /// Repaints when the game has drawn a new frame, and quits once the game has ended.
    fn check_screen(&mut self, cx: &mut Context<Self>) {
        if self.screen.is_finished() {
            cx.quit();
            return;
        }
        let frames = self.screen.frames();
        if frames != self.painted {
            self.painted = frames;
            cx.notify();
        }
    }

    fn send(&self, key: Option<KeyEvent>) {
        // The game has ended if nothing receives the key, and the window is about to close.
        if let Some(key) = key {
            let _ = self.keys.send(Event::Key(key));
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent) {
        let kind = if event.is_held {
            KeyEventKind::Repeat
        } else {
            KeyEventKind::Press
        };
        self.send(key_event(&event.keystroke, kind));
    }

    fn key_up(&mut self, event: &KeyUpEvent) {
        self.send(key_event(&event.keystroke, KeyEventKind::Release));
    }

    fn modifiers_changed(&mut self, event: &ModifiersChangedEvent) {
        for key in modifier_events(self.modifiers, event.modifiers) {
            self.send(Some(key));
        }
        self.modifiers = event.modifiers;
    }
}

impl Render for CellView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewport = window.viewport_size();
        let columns = (viewport.width / self.cell.width).floor();
        let rows = (viewport.height / self.cell.height).floor();
        self.screen.set_size(
            columns.clamp(1.0, 500.0) as u16,
            rows.clamp(1.0, 300.0) as u16,
        );

        let cell = self.cell;
        let scale = window.scale_factor();
        let (lines, box_lines) = self
            .screen
            .with_frame(|buffer| (paint_rows(buffer), box_lines(buffer)));
        let strokes = box_lines.into_iter().flat_map(move |line| {
            box_strokes(line.arms, line.column, line.row, cell, scale)
                .into_iter()
                .map(move |bounds| {
                    div()
                        .absolute()
                        .left(bounds.origin.x)
                        .top(bounds.origin.y)
                        .w(bounds.size.width)
                        .h(bounds.size.height)
                        .bg(line.color)
                })
        });
        div()
            .relative()
            .size_full()
            .bg(rgb(DEFAULT_BG))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|view, event, _, _| view.key_down(event)))
            .on_key_up(cx.listener(|view, event, _, _| view.key_up(event)))
            .on_modifiers_changed(cx.listener(|view, event, _, _| view.modifiers_changed(event)))
            .font_family(FONT_FAMILY)
            .text_size(px(FONT_SIZE))
            .line_height(cell.height)
            .children(
                lines
                    .into_iter()
                    .map(move |line| div().h(cell.height).whitespace_nowrap().child(line)),
            )
            .children(strokes)
    }
}

/// Each row of the frame as text, with a run for each stretch of cells styled alike.
fn paint_rows(buffer: &Buffer) -> Vec<StyledText> {
    let area = buffer.area;
    (area.top()..area.bottom())
        .map(|y| {
            let (text, runs) = row_runs((area.left()..area.right()).map(|x| &buffer[(x, y)]));
            StyledText::new(text).with_runs(runs)
        })
        .collect()
}

/// A row's text and its runs. Cells marked to skip are covered by the wide cell before them.
fn row_runs<'a>(cells: impl Iterator<Item = &'a Cell>) -> (String, Vec<TextRun>) {
    let mut text = String::new();
    let mut runs: Vec<TextRun> = Vec::new();
    for cell in cells.filter(|cell| !cell.skip) {
        let symbol = match cell.symbol() {
            "" => " ",
            symbol => symbol,
        };
        let run = match shade_coverage(symbol) {
            Some(coverage) => {
                text.push(' ');
                filled_run(cell_run(cell, 1), coverage)
            }
            // The window draws box lines itself, over the cell's background.
            None if box_arms(symbol).is_some() => {
                text.push(' ');
                cell_run(cell, 1)
            }
            None => {
                text.push_str(symbol);
                cell_run(cell, symbol.len())
            }
        };
        match runs.last_mut() {
            Some(last) if same_style(last, &run) => last.len += run.len,
            _ => runs.push(run),
        }
    }
    (text, runs)
}

/// How much of its cell a block or shade character covers in its text color. Fonts draw these
/// shorter than a row, which leaves a band of the background between rows, so the window fills
/// the whole cell with the mixed color instead.
fn shade_coverage(symbol: &str) -> Option<f32> {
    match symbol {
        "█" => Some(1.0),
        "▓" => Some(0.75),
        "▒" => Some(0.5),
        "░" => Some(0.25),
        _ => None,
    }
}

/// A run that shows a cell filled with its text color mixed over its background, `coverage`
/// of the way.
fn filled_run(mut run: TextRun, coverage: f32) -> TextRun {
    let fg = run.color.to_rgb();
    let bg = run
        .background_color
        .unwrap_or_else(|| rgb(DEFAULT_BG).into())
        .to_rgb();
    let amount = coverage * fg.a;
    let mix = |over: f32, under: f32| under + (over - under) * amount;
    run.background_color = Some(
        Rgba {
            r: mix(fg.r, bg.r),
            g: mix(fg.g, bg.g),
            b: mix(fg.b, bg.b),
            a: 1.0,
        }
        .into(),
    );
    run
}

/// Which edges of its cell a box drawing character's lines reach.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Arms {
    up: bool,
    down: bool,
    left: bool,
    right: bool,
}

/// The arms of a light box drawing character, which ratatui uses for borders. Fonts draw these
/// shorter than a row, so vertical lines break between rows unless the window draws them.
fn box_arms(symbol: &str) -> Option<Arms> {
    let (up, down, left, right) = match symbol {
        "─" => (false, false, true, true),
        "│" => (true, true, false, false),
        "┌" | "╭" => (false, true, false, true),
        "┐" | "╮" => (false, true, true, false),
        "└" | "╰" => (true, false, false, true),
        "┘" | "╯" => (true, false, true, false),
        "├" => (true, true, false, true),
        "┤" => (true, true, true, false),
        "┬" => (false, true, true, true),
        "┴" => (true, false, true, true),
        "┼" => (true, true, true, true),
        _ => return None,
    };
    Some(Arms {
        up,
        down,
        left,
        right,
    })
}

/// A box drawing character to draw: its cell and color.
struct BoxLine {
    column: u16,
    row: u16,
    arms: Arms,
    color: Hsla,
}

/// Every box drawing character in the frame.
fn box_lines(buffer: &Buffer) -> Vec<BoxLine> {
    let area = buffer.area;
    (area.top()..area.bottom())
        .flat_map(|y| (area.left()..area.right()).map(move |x| (x, y)))
        .filter_map(|(x, y)| {
            let cell = &buffer[(x, y)];
            let arms = box_arms(cell.symbol())?;
            Some(BoxLine {
                column: x - area.left(),
                row: y - area.top(),
                arms,
                color: cell_run(cell, 1).color,
            })
        })
        .collect()
}

/// The rectangles that draw a box character's arms. Each runs from the cell's center to the
/// edges it reaches, and every edge is on a device pixel, so lines in cells side by side or
/// one above the other meet with no gap.
fn box_strokes(
    arms: Arms,
    column: u16,
    row: u16,
    cell: Size<Pixels>,
    scale: f32,
) -> Vec<Bounds<Pixels>> {
    let snap = |value: f32| (value * scale).round() / scale;
    let (width, height) = (f32::from(cell.width), f32::from(cell.height));
    let stroke = snap(BOX_LINE_WIDTH).max(1.0 / scale);
    let (left, top) = (column as f32 * width, row as f32 * height);
    let (right, bottom) = (snap(left + width), snap(top + height));
    let (left, top) = (snap(left), snap(top));
    let center_x = snap(left + width / 2.0 - stroke / 2.0);
    let center_y = snap(top + height / 2.0 - stroke / 2.0);
    let rect = |x0: f32, y0: f32, x1: f32, y1: f32| {
        Bounds::new(point(px(x0), px(y0)), size(px(x1 - x0), px(y1 - y0)))
    };

    let mut strokes = Vec::new();
    if arms.up || arms.down {
        let y0 = if arms.up { top } else { center_y };
        let y1 = if arms.down { bottom } else { center_y + stroke };
        strokes.push(rect(center_x, y0, center_x + stroke, y1));
    }
    if arms.left || arms.right {
        let x0 = if arms.left { left } else { center_x };
        let x1 = if arms.right { right } else { center_x + stroke };
        strokes.push(rect(x0, center_y, x1, center_y + stroke));
    }
    strokes
}

fn same_style(a: &TextRun, b: &TextRun) -> bool {
    a.font == b.font && a.color == b.color && a.background_color == b.background_color
}

/// How one cell's text is drawn: its colors, swapped when reversed, and bold or dim.
fn cell_run(cell: &Cell, len: usize) -> TextRun {
    let mut fg = color(cell.fg).unwrap_or_else(|| rgb(DEFAULT_FG).into());
    let mut bg = color(cell.bg);
    if cell.modifier.contains(Modifier::REVERSED) {
        let swapped_bg = Some(fg);
        fg = bg.unwrap_or_else(|| rgb(DEFAULT_BG).into());
        bg = swapped_bg;
    }
    if cell.modifier.contains(Modifier::DIM) {
        fg.a *= DIM_OPACITY;
    }
    let base = font(FONT_FAMILY);
    let font: Font = if cell.modifier.contains(Modifier::BOLD) {
        base.bold()
    } else {
        base
    };
    TextRun {
        len,
        font,
        color: fg,
        background_color: bg,
        underline: None,
        strikethrough: None,
    }
}

/// The color a terminal would show, or None for the terminal's default.
fn color(color: Color) -> Option<Hsla> {
    let value = match color {
        Color::Reset => return None,
        Color::Black => ANSI_COLORS[0],
        Color::Red => ANSI_COLORS[1],
        Color::Green => ANSI_COLORS[2],
        Color::Yellow => ANSI_COLORS[3],
        Color::Blue => ANSI_COLORS[4],
        Color::Magenta => ANSI_COLORS[5],
        Color::Cyan => ANSI_COLORS[6],
        Color::Gray => ANSI_COLORS[7],
        Color::DarkGray => ANSI_COLORS[8],
        Color::LightRed => ANSI_COLORS[9],
        Color::LightGreen => ANSI_COLORS[10],
        Color::LightYellow => ANSI_COLORS[11],
        Color::LightBlue => ANSI_COLORS[12],
        Color::LightMagenta => ANSI_COLORS[13],
        Color::LightCyan => ANSI_COLORS[14],
        Color::White => ANSI_COLORS[15],
        Color::Rgb(r, g, b) => u32::from_be_bytes([0, r, g, b]),
        Color::Indexed(index) => indexed_color(index),
    };
    Some(rgb(value).into())
}

/// The 256-color palette: the 16 terminal colors, a 6 by 6 by 6 color cube, then 24 grays.
fn indexed_color(index: u8) -> u32 {
    match index {
        0..=15 => ANSI_COLORS[index as usize],
        16..=231 => {
            let level = |step: u8| if step == 0 { 0 } else { 55 + step * 40 };
            let cube = index - 16;
            u32::from_be_bytes([0, level(cube / 36), level(cube / 6 % 6), level(cube % 6)])
        }
        232..=255 => {
            let gray = 8 + (index - 232) * 10;
            u32::from_be_bytes([0, gray, gray, gray])
        }
    }
}

/// A window keystroke as the terminal would report it, or None for keys the game never reads.
fn key_event(keystroke: &Keystroke, kind: KeyEventKind) -> Option<KeyEvent> {
    let code = match keystroke.key.as_str() {
        "left" => KeyCode::Left,
        "right" => KeyCode::Right,
        "up" => KeyCode::Up,
        "down" => KeyCode::Down,
        "escape" => KeyCode::Esc,
        "enter" => KeyCode::Enter,
        "tab" => KeyCode::Tab,
        "backspace" => KeyCode::Backspace,
        "delete" => KeyCode::Delete,
        "space" => KeyCode::Char(' '),
        key => match single_char(key) {
            Some(c) => KeyCode::Char(typed_char(keystroke).unwrap_or(c)),
            None => KeyCode::F(key.strip_prefix('f')?.parse().ok()?),
        },
    };
    Some(KeyEvent::new_with_kind(
        code,
        key_modifiers(keystroke.modifiers),
        kind,
    ))
}

/// The character a key types, such as a capital with Shift. Keys held with Ctrl report the
/// key itself, as a terminal does, so Ctrl+C stays C.
fn typed_char(keystroke: &Keystroke) -> Option<char> {
    if keystroke.modifiers.control {
        return None;
    }
    single_char(keystroke.key_char.as_deref()?)
}

fn single_char(text: &str) -> Option<char> {
    let mut chars = text.chars();
    let c = chars.next()?;
    chars.next().is_none().then_some(c)
}

fn key_modifiers(modifiers: Modifiers) -> KeyModifiers {
    let mut result = KeyModifiers::NONE;
    for (held, flag) in [
        (modifiers.shift, KeyModifiers::SHIFT),
        (modifiers.control, KeyModifiers::CONTROL),
        (modifiers.alt, KeyModifiers::ALT),
        (modifiers.platform, KeyModifiers::SUPER),
    ] {
        if held {
            result |= flag;
        }
    }
    result
}

/// Shift or Ctrl going down or coming up, as the key events an enhanced terminal sends for
/// them alone. The window does not say which side, so both count as the left key.
fn modifier_events(before: Modifiers, after: Modifiers) -> Vec<KeyEvent> {
    [
        (before.shift, after.shift, ModifierKeyCode::LeftShift),
        (before.control, after.control, ModifierKeyCode::LeftControl),
    ]
    .into_iter()
    .filter(|(was_held, held, _)| was_held != held)
    .map(|(_, held, code)| {
        let kind = if held {
            KeyEventKind::Press
        } else {
            KeyEventKind::Release
        };
        KeyEvent::new_with_kind(KeyCode::Modifier(code), key_modifiers(after), kind)
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::layout::Rect;
    use ratatui::style::Style;

    fn keystroke(key: &str, key_char: Option<&str>, modifiers: Modifiers) -> Keystroke {
        Keystroke {
            modifiers,
            key: key.into(),
            key_char: key_char.map(Into::into),
        }
    }

    fn press(key: &str, key_char: Option<&str>, modifiers: Modifiers) -> Option<KeyEvent> {
        key_event(&keystroke(key, key_char, modifiers), KeyEventKind::Press)
    }

    #[test]
    fn test_named_keys_map_to_terminal_key_codes() {
        let none = Modifiers::default();
        for (key, code) in [
            ("left", KeyCode::Left),
            ("right", KeyCode::Right),
            ("up", KeyCode::Up),
            ("down", KeyCode::Down),
            ("escape", KeyCode::Esc),
            ("enter", KeyCode::Enter),
            ("tab", KeyCode::Tab),
            ("backspace", KeyCode::Backspace),
            ("space", KeyCode::Char(' ')),
            ("f1", KeyCode::F(1)),
            ("f12", KeyCode::F(12)),
        ] {
            assert_eq!(
                press(key, None, none).map(|event| event.code),
                Some(code),
                "{key}"
            );
        }
        assert_eq!(press("home", None, none), None);
        assert_eq!(press("pageup", None, none), None);
    }

    #[test]
    fn test_letters_type_what_the_key_types_except_with_ctrl() {
        let shift = Modifiers::shift();
        let typed = press("a", Some("A"), shift).unwrap();
        assert_eq!(typed.code, KeyCode::Char('A'));
        assert_eq!(typed.modifiers, KeyModifiers::SHIFT);

        let ctrl_c = press("c", None, Modifiers::control()).unwrap();
        assert_eq!(ctrl_c.code, KeyCode::Char('c'));
        assert_eq!(ctrl_c.modifiers, KeyModifiers::CONTROL);
        // The letter "f" is a key, not a function key.
        assert_eq!(
            press("f", Some("f"), Modifiers::default()).map(|event| event.code),
            Some(KeyCode::Char('f'))
        );
    }

    #[test]
    fn test_held_and_released_keys_keep_their_kind() {
        let left = keystroke("left", None, Modifiers::default());
        for kind in [KeyEventKind::Repeat, KeyEventKind::Release] {
            assert_eq!(key_event(&left, kind).unwrap().kind, kind);
        }
    }

    #[test]
    fn test_shift_and_ctrl_alone_press_and_release_like_an_enhanced_terminal() {
        let none = Modifiers::default();
        let pressed = modifier_events(none, Modifiers::shift());
        assert_eq!(pressed.len(), 1);
        assert_eq!(
            pressed[0].code,
            KeyCode::Modifier(ModifierKeyCode::LeftShift)
        );
        assert_eq!(pressed[0].kind, KeyEventKind::Press);

        let released = modifier_events(Modifiers::control(), none);
        assert_eq!(released.len(), 1);
        assert_eq!(
            released[0].code,
            KeyCode::Modifier(ModifierKeyCode::LeftControl)
        );
        assert_eq!(released[0].kind, KeyEventKind::Release);

        // Alt and Command are not play keys.
        assert!(modifier_events(none, Modifiers::alt()).is_empty());
    }

    #[test]
    fn test_rows_merge_cells_styled_alike_into_one_run() {
        let mut buffer = Buffer::empty(Rect::new(0, 0, 5, 1));
        buffer.set_string(0, 0, "ab", Style::default().fg(Color::Red));
        buffer.set_string(2, 0, "cd", Style::default().fg(Color::Cyan).bg(Color::Blue));
        let (text, runs) = row_runs((0..5).map(|x| &buffer[(x, 0)]));

        assert_eq!(text, "abcd ");
        let lens: Vec<usize> = runs.iter().map(|run| run.len).collect();
        assert_eq!(lens, ["ab".len(), "cd".len(), " ".len()]);
        assert_eq!(runs[0].color, rgb(ANSI_COLORS[1]).into());
        assert_eq!(runs[1].background_color, Some(rgb(ANSI_COLORS[4]).into()));
        assert_eq!(runs[2].background_color, None);
    }

    #[test]
    fn test_block_and_shade_characters_fill_their_whole_cell() {
        let mut buffer = Buffer::empty(Rect::new(0, 0, 3, 1));
        let red = Style::default().fg(Color::Rgb(200, 0, 0));
        buffer.set_string(0, 0, "█", red);
        buffer.set_string(1, 0, "▓", red.bg(Color::Rgb(0, 0, 100)));
        buffer.set_string(2, 0, "░", red);
        let (text, runs) = row_runs((0..3).map(|x| &buffer[(x, 0)]));

        assert_eq!(text, "   ");
        let backgrounds: Vec<Rgba> = runs
            .iter()
            .map(|run| run.background_color.unwrap().to_rgb())
            .collect();
        let close = |color: Rgba, (r, g, b): (f32, f32, f32)| {
            [(color.r, r), (color.g, g), (color.b, b)]
                .iter()
                .all(|(got, want)| (got - want / 255.0).abs() < 0.01)
        };
        assert!(close(backgrounds[0], (200.0, 0.0, 0.0)));
        assert!(close(backgrounds[1], (150.0, 0.0, 25.0)));
        assert!(close(backgrounds[2], (50.0, 0.0, 0.0)));
    }

    #[test]
    fn test_box_lines_are_drawn_by_the_window_and_reach_their_cell_edges() {
        let mut buffer = Buffer::empty(Rect::new(0, 0, 3, 2));
        buffer.set_string(0, 0, "┌─┐", Style::default().fg(Color::Red));
        buffer.set_string(0, 1, "│ │", Style::default().fg(Color::Red));
        let (text, _) = row_runs((0..3).map(|x| &buffer[(x, 0)]));
        assert_eq!(text, "   ");

        let lines = box_lines(&buffer);
        assert_eq!(lines.len(), 5);
        assert!(
            lines
                .iter()
                .all(|line| line.color == rgb(ANSI_COLORS[1]).into())
        );

        let cell = size(px(10.0), px(20.0));
        let corner = box_strokes(lines[0].arms, 0, 0, cell, 2.0);
        // From the center down to the bottom edge, and from the center to the right edge.
        assert_eq!(corner[0].bottom(), px(20.0));
        assert_eq!(corner[1].right(), px(10.0));
        // The side below starts where the corner ends, so the rows meet.
        let side = box_strokes(lines[3].arms, 0, 1, cell, 2.0);
        assert_eq!(side[0].top(), px(20.0));
        assert_eq!(side[0].bottom(), px(40.0));
        assert_eq!(side[0].left(), corner[0].left());
        assert_eq!(side[0].size.width, px(1.0));
    }

    #[test]
    fn test_reversed_cells_swap_colors_and_bold_cells_use_the_bold_font() {
        let mut cell = Cell::default();
        cell.set_style(
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::REVERSED | Modifier::BOLD),
        );
        let run = cell_run(&cell, 1);
        assert_eq!(run.color, rgb(DEFAULT_BG).into());
        assert_eq!(run.background_color, Some(rgb(ANSI_COLORS[3]).into()));
        assert_eq!(run.font, font(FONT_FAMILY).bold());
    }

    #[test]
    fn test_terminal_colors_match_the_palette() {
        assert_eq!(color(Color::Reset), None);
        assert_eq!(color(Color::Rgb(255, 140, 0)), Some(rgb(0xff8c00).into()));
        assert_eq!(indexed_color(9), ANSI_COLORS[9]);
        assert_eq!(indexed_color(16), 0x000000);
        assert_eq!(indexed_color(231), 0xffffff);
        assert_eq!(indexed_color(232), 0x080808);
        assert_eq!(indexed_color(255), 0xeeeeee);
    }
}
