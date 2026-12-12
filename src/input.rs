use crate::controls::{Controls, Key};
use crate::high_scores::TextInput;
use crate::menu::{KeyCapture, MenuInput};
use crossterm::event::{
    self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, ModifierKeyCode,
};
use std::sync::mpsc::Receiver;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputAction {
    MoveLeft,
    MoveRight,
    MoveDown,
    RotateClockwise,
    RotateCounterClockwise,
    HardDrop,
    Hold,
    Pause,
    ToggleHelp,
    Quit,
}

impl InputAction {
    /// Whether holding the key should keep acting: moves and Soft Drop do, while rotation,
    /// Hard Drop, Hold and the screen keys act once per press.
    pub fn repeats_when_held(self) -> bool {
        matches!(
            self,
            InputAction::MoveLeft | InputAction::MoveRight | InputAction::MoveDown
        )
    }
}

/// Presses of one key closer together than this are taken to be the system repeating a held
/// key. System repeat comes every 30 to 90 ms, while a player tapping the same key rarely
/// manages two presses this close together.
pub const REPEAT_GAP: Duration = Duration::from_millis(120);

/// Guesses which presses are the system's key repeat, on terminals that report no key
/// releases (Guideline 5.2). The first repeat after the system's repeat delay looks like a
/// new press and still acts, but the steady repeats after it are caught, so holding a
/// rotation or Hard Drop key acts at most twice instead of over and over.
#[derive(Debug, Default)]
pub struct RepeatGuard {
    /// When each action's key was last pressed, including caught repeats, so a whole run of
    /// repeats is caught.
    last_press: Vec<(InputAction, Duration)>,
}

impl RepeatGuard {
    /// Records a press at `now` and says whether it looks like a repeat of a held key.
    pub fn is_repeat(&mut self, action: InputAction, now: Duration) -> bool {
        match self.last_press.iter_mut().find(|(seen, _)| *seen == action) {
            Some((_, last)) => {
                let gap = now.saturating_sub(*last);
                *last = now;
                gap < REPEAT_GAP
            }
            None => {
                self.last_press.push((action, now));
                false
            }
        }
    }

    /// Records a release, which proves the next press is a new one.
    pub fn release(&mut self, action: InputAction) {
        self.last_press.retain(|(seen, _)| *seen != action);
    }
}

/// A key going down or coming up. Releases only arrive on terminals with keyboard enhancement.
#[derive(Debug, PartialEq, Clone, Copy)]
pub enum InputEvent {
    Pressed(InputAction),
    Released(InputAction),
}

/// Reads key events, from the terminal or from a window, and turns them into game, menu and
/// text input.
#[derive(Default)]
pub struct InputHandler {
    controls: Controls,
    /// True while the terminal reports Shift and Ctrl as keys of their own.
    modifier_keys: bool,
    /// Key events sent by a window, read instead of the terminal's.
    events: Option<Receiver<Event>>,
}

impl InputHandler {
    /// Maps play keys with the given bindings (Guideline 4).
    pub fn new(controls: Controls) -> Self {
        Self {
            controls,
            modifier_keys: false,
            events: None,
        }
    }

    /// Reads the key events a window sends, in the terminal's form, instead of the terminal's.
    pub fn from_events(controls: Controls, events: Receiver<Event>) -> Self {
        Self {
            events: Some(events),
            ..Self::new(controls)
        }
    }

    /// Uses new key bindings, from the Controls page.
    pub fn set_controls(&mut self, controls: Controls) {
        self.controls = controls;
    }

    /// Says whether the terminal now reports Shift and Ctrl alone, as it does during play
    /// on terminals with keyboard enhancement.
    pub fn set_modifier_keys(&mut self, reported: bool) {
        self.modifier_keys = reported;
    }

    /// Returns the next game input, skipping events that map to nothing. Does not block.
    pub fn poll_input(&self) -> Option<InputEvent> {
        self.poll_keys(|key| self.key_to_event(key))
    }

    /// Returns the next menu input, skipping events that map to nothing. Does not block.
    pub fn poll_menu_input(&self) -> Option<MenuInput> {
        self.poll_keys(key_to_menu_input)
    }

    /// Returns the next key pressed for the Controls page to bind, skipping keys that cannot be
    /// bound. Does not block.
    pub fn poll_key_capture(&self) -> Option<KeyCapture> {
        self.poll_keys(key_to_capture)
    }

    /// Returns the next key for typing a name, skipping events that map to nothing. Does not
    /// block.
    pub fn poll_text_input(&self) -> Option<TextInput> {
        self.poll_keys(key_to_text_input)
    }

    /// Returns the next key press, skipping other events. Does not block. The result is true
    /// for Ctrl+C, which means the player wants to leave.
    pub fn poll_key_press(&self) -> Option<bool> {
        self.poll_keys(|key| (key.kind == KeyEventKind::Press).then(|| is_ctrl_c(key)))
    }

    /// Returns the first waiting key event that `map` turns into something, dropping the events
    /// before it. Does not block.
    fn poll_keys<T>(&self, map: impl Fn(KeyEvent) -> Option<T>) -> Option<T> {
        while let Some(event) = self.next_event() {
            if let Event::Key(key) = event
                && let Some(input) = map(key)
            {
                return Some(input);
            }
        }
        None
    }

    /// The next waiting event, or None if there is none or the terminal cannot be read.
    fn next_event(&self) -> Option<Event> {
        if let Some(events) = &self.events {
            return events.try_recv().ok();
        }
        match event::poll(Duration::ZERO) {
            Ok(true) => event::read().ok(),
            _ => None,
        }
    }

    fn key_to_event(&self, key: KeyEvent) -> Option<InputEvent> {
        // When Ctrl is a play key the player may still be holding it while pressing another
        // key, so Ctrl+C must act as C rather than quit. Q still quits.
        // Ctrl's own key event also carries the Ctrl modifier.
        let ctrl_is_a_play_key = (self.modifier_keys && self.controls.binds_ctrl())
            || matches!(key.code, KeyCode::Modifier(_));
        let action = if key.modifiers.contains(KeyModifiers::CONTROL) && !ctrl_is_a_play_key {
            // Raw mode delivers Ctrl+C as a key, and it must not act as Hold.
            is_ctrl_c(key).then_some(InputAction::Quit)
        } else {
            self.key_to_action(key.code)
        }?;

        match key.kind {
            KeyEventKind::Press => Some(InputEvent::Pressed(action)),
            KeyEventKind::Release => Some(InputEvent::Released(action)),
            // The game makes its own Auto-Repeat, and rotation and drops must not repeat.
            KeyEventKind::Repeat => None,
        }
    }

    /// The action bound to a key, from the player's controls (Guideline 4).
    fn key_to_action(&self, key_code: KeyCode) -> Option<InputAction> {
        self.controls.action_for(key_from_code(key_code)?)
    }
}

/// The bindable key for a terminal key code, if it is one.
fn key_from_code(key_code: KeyCode) -> Option<Key> {
    let key = match key_code {
        KeyCode::Char(c) => Key::char(c),
        KeyCode::Left => Key::Left,
        KeyCode::Right => Key::Right,
        KeyCode::Up => Key::Up,
        KeyCode::Down => Key::Down,
        KeyCode::Esc => Key::Esc,
        KeyCode::Enter => Key::Enter,
        KeyCode::Tab => Key::Tab,
        KeyCode::Backspace => Key::Backspace,
        KeyCode::F(n) => Key::F(n),
        KeyCode::Modifier(ModifierKeyCode::LeftShift | ModifierKeyCode::RightShift) => Key::Shift,
        KeyCode::Modifier(ModifierKeyCode::LeftControl | ModifierKeyCode::RightControl) => {
            Key::Ctrl
        }
        _ => return None,
    };
    Some(key)
}

fn is_ctrl_c(key: KeyEvent) -> bool {
    key.modifiers.contains(KeyModifiers::CONTROL)
        && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('C'))
}

/// Menu keys, kept apart from play keys so that X or a digit does not move the selection.
fn key_to_menu_input(key: KeyEvent) -> Option<MenuInput> {
    if key.kind != KeyEventKind::Press {
        return None;
    }
    if key.modifiers.contains(KeyModifiers::CONTROL) {
        return is_ctrl_c(key).then_some(MenuInput::Quit);
    }
    match key.code {
        KeyCode::Up => Some(MenuInput::Up),
        KeyCode::Down => Some(MenuInput::Down),
        KeyCode::Left => Some(MenuInput::Left),
        KeyCode::Right => Some(MenuInput::Right),
        KeyCode::Enter | KeyCode::Char(' ') => Some(MenuInput::Select),
        KeyCode::Esc => Some(MenuInput::Back),
        KeyCode::Backspace | KeyCode::Delete => Some(MenuInput::Remove),
        KeyCode::Char('q') | KeyCode::Char('Q') => Some(MenuInput::Quit),
        _ => None,
    }
}

/// A key to bind on the Controls page. Esc cancels, so it can only be bound in the config file.
/// Keys held with Ctrl or Alt are skipped, since play reads keys without them.
fn key_to_capture(key: KeyEvent) -> Option<KeyCapture> {
    if key.kind != KeyEventKind::Press {
        return None;
    }
    if is_ctrl_c(key) {
        return Some(KeyCapture::Quit);
    }
    match key.code {
        KeyCode::Esc => return Some(KeyCapture::Cancel),
        // Shift and Ctrl's own key events carry their modifier.
        KeyCode::Modifier(_) => {}
        _ if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
        {
            return None;
        }
        _ => {}
    }
    key_from_code(key.code).map(KeyCapture::Key)
}

/// Keys for typing a name. Held keys repeat, as they do in any text field.
fn key_to_text_input(key: KeyEvent) -> Option<TextInput> {
    if key.kind == KeyEventKind::Release {
        return None;
    }
    if key.modifiers.contains(KeyModifiers::CONTROL) {
        return is_ctrl_c(key).then_some(TextInput::Quit);
    }
    match key.code {
        KeyCode::Enter => Some(TextInput::Enter),
        KeyCode::Backspace => Some(TextInput::Backspace),
        KeyCode::Char(c) => Some(TextInput::Char(c)),
        _ => None,
    }
}

/// Left and right Auto-Repeat (Guideline 5.2). Needs key release events to work.
///
/// Holding a direction repeats it after an initial delay. Pressing the opposite direction
/// takes over with a fresh delay, and releasing it hands back to the direction still held.
pub struct AutoRepeat {
    delay: Duration,
    interval: Duration,
    left_held: bool,
    right_held: bool,
    direction: Option<i32>,
    timer: Duration,
}

impl AutoRepeat {
    pub fn new(delay: Duration, interval: Duration) -> Self {
        Self {
            delay,
            interval,
            left_held: false,
            right_held: false,
            direction: None,
            timer: Duration::ZERO,
        }
    }

    /// Records a direction key going down: -1 for left, 1 for right.
    pub fn press(&mut self, direction: i32) {
        self.set_held(direction, true);
        self.direction = Some(direction);
        self.timer = self.delay;
    }

    /// Records a direction key coming up.
    pub fn release(&mut self, direction: i32) {
        self.set_held(direction, false);
        if self.direction != Some(direction) {
            return;
        }
        let other_held = if direction < 0 {
            self.right_held
        } else {
            self.left_held
        };
        self.direction = other_held.then_some(-direction);
        self.timer = self.delay;
    }

    /// Advances time and returns the direction and number of moves now due.
    pub fn update(&mut self, dt: Duration) -> (i32, u32) {
        let Some(direction) = self.direction else {
            return (0, 0);
        };
        if dt < self.timer {
            self.timer -= dt;
            return (direction, 0);
        }
        let past_due = dt - self.timer;
        let moves = 1 + (past_due.as_nanos() / self.interval.as_nanos()) as u32;
        self.timer = self.interval * moves - past_due;
        (direction, moves)
    }

    fn set_held(&mut self, direction: i32, held: bool) {
        if direction < 0 {
            self.left_held = held;
        } else {
            self.right_held = held;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyEventState;

    const MS_300: Duration = Duration::from_millis(300);
    const MS_50: Duration = Duration::from_millis(50);

    fn key(code: KeyCode, modifiers: KeyModifiers, kind: KeyEventKind) -> KeyEvent {
        KeyEvent {
            code,
            modifiers,
            kind,
            state: KeyEventState::NONE,
        }
    }

    #[test]
    fn test_window_key_events_map_like_terminal_ones_and_skip_the_rest() {
        let (sender, events) = std::sync::mpsc::channel();
        let handler = InputHandler::from_events(Controls::default(), events);
        let left = |kind| key(KeyCode::Left, KeyModifiers::NONE, kind);
        sender.send(Event::FocusGained).unwrap();
        sender.send(Event::Key(left(KeyEventKind::Repeat))).unwrap();
        sender.send(Event::Key(left(KeyEventKind::Press))).unwrap();
        sender
            .send(Event::Key(left(KeyEventKind::Release)))
            .unwrap();

        assert_eq!(
            handler.poll_input(),
            Some(InputEvent::Pressed(InputAction::MoveLeft))
        );
        assert_eq!(
            handler.poll_input(),
            Some(InputEvent::Released(InputAction::MoveLeft))
        );
        assert_eq!(handler.poll_input(), None);
    }

    #[test]
    fn test_window_key_events_reach_every_kind_of_input() {
        let (sender, events) = std::sync::mpsc::channel();
        let handler = InputHandler::from_events(Controls::default(), events);
        let press = |code| Event::Key(key(code, KeyModifiers::NONE, KeyEventKind::Press));
        sender.send(press(KeyCode::Enter)).unwrap();
        sender.send(press(KeyCode::Char('a'))).unwrap();
        sender.send(press(KeyCode::Char('x'))).unwrap();
        sender.send(press(KeyCode::Esc)).unwrap();

        assert_eq!(handler.poll_menu_input(), Some(MenuInput::Select));
        assert_eq!(handler.poll_text_input(), Some(TextInput::Char('a')));
        assert_eq!(handler.poll_key_press(), Some(false));
        assert_eq!(handler.poll_key_capture(), Some(KeyCapture::Cancel));
        // A closed window sends nothing more.
        drop(sender);
        assert_eq!(handler.poll_key_press(), None);
    }

    #[test]
    fn test_key_map_matches_guideline_table() {
        let handler = InputHandler::default();
        let cases = [
            (KeyCode::Left, InputAction::MoveLeft),
            (KeyCode::Char('4'), InputAction::MoveLeft),
            (KeyCode::Right, InputAction::MoveRight),
            (KeyCode::Char('6'), InputAction::MoveRight),
            (KeyCode::Char(' '), InputAction::HardDrop),
            (KeyCode::Char('8'), InputAction::HardDrop),
            (KeyCode::Down, InputAction::MoveDown),
            (KeyCode::Char('2'), InputAction::MoveDown),
            (KeyCode::Up, InputAction::RotateClockwise),
            (KeyCode::Char('x'), InputAction::RotateClockwise),
            (KeyCode::Char('1'), InputAction::RotateClockwise),
            (KeyCode::Char('5'), InputAction::RotateClockwise),
            (KeyCode::Char('9'), InputAction::RotateClockwise),
            (KeyCode::Char('z'), InputAction::RotateCounterClockwise),
            (KeyCode::Char('3'), InputAction::RotateCounterClockwise),
            (KeyCode::Char('7'), InputAction::RotateCounterClockwise),
            (KeyCode::Char('c'), InputAction::Hold),
            (KeyCode::Char('0'), InputAction::Hold),
            (KeyCode::Esc, InputAction::Pause),
            (KeyCode::F(1), InputAction::Pause),
            (KeyCode::Char('p'), InputAction::Pause),
            (KeyCode::Char('h'), InputAction::ToggleHelp),
            (KeyCode::Char('H'), InputAction::ToggleHelp),
            (KeyCode::Char('q'), InputAction::Quit),
        ];
        for (code, action) in cases {
            assert_eq!(handler.key_to_action(code), Some(action), "{code:?}");
        }
    }

    #[test]
    fn test_letters_work_with_caps_lock() {
        let handler = InputHandler::default();
        assert_eq!(
            handler.key_to_action(KeyCode::Char('X')),
            Some(InputAction::RotateClockwise)
        );
        assert_eq!(
            handler.key_to_action(KeyCode::Char('C')),
            Some(InputAction::Hold)
        );
    }

    #[test]
    fn test_unmapped_keys_do_nothing() {
        let handler = InputHandler::default();
        for code in [
            KeyCode::Backspace,
            KeyCode::Enter,
            KeyCode::Tab,
            KeyCode::Char('a'),
            KeyCode::F(2),
        ] {
            assert_eq!(handler.key_to_action(code), None, "{code:?}");
        }
    }

    #[test]
    fn test_ctrl_c_quits_instead_of_holding() {
        let handler = InputHandler::default();
        let event = key(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
            KeyEventKind::Press,
        );
        assert_eq!(
            handler.key_to_event(event),
            Some(InputEvent::Pressed(InputAction::Quit))
        );
    }

    #[test]
    fn test_other_ctrl_keys_do_nothing() {
        let handler = InputHandler::default();
        let event = key(
            KeyCode::Char('z'),
            KeyModifiers::CONTROL,
            KeyEventKind::Press,
        );
        assert_eq!(handler.key_to_event(event), None);
    }

    #[test]
    fn test_shift_and_ctrl_alone_hold_and_rotate_counterclockwise() {
        let handler = InputHandler::default();
        let cases = [
            (
                ModifierKeyCode::LeftShift,
                KeyModifiers::SHIFT,
                InputAction::Hold,
            ),
            (
                ModifierKeyCode::RightShift,
                KeyModifiers::SHIFT,
                InputAction::Hold,
            ),
            (
                ModifierKeyCode::LeftControl,
                KeyModifiers::CONTROL,
                InputAction::RotateCounterClockwise,
            ),
            (
                ModifierKeyCode::RightControl,
                KeyModifiers::NONE,
                InputAction::RotateCounterClockwise,
            ),
        ];
        for (code, modifiers, action) in cases {
            let event = key(KeyCode::Modifier(code), modifiers, KeyEventKind::Press);
            assert_eq!(
                handler.key_to_event(event),
                Some(InputEvent::Pressed(action)),
                "{code:?}"
            );
        }
        let alt = key(
            KeyCode::Modifier(ModifierKeyCode::LeftAlt),
            KeyModifiers::ALT,
            KeyEventKind::Press,
        );
        assert_eq!(handler.key_to_event(alt), None);
    }

    #[test]
    fn test_held_ctrl_does_not_turn_play_keys_into_quit_when_ctrl_is_a_play_key() {
        let mut handler = InputHandler::default();
        handler.set_modifier_keys(true);
        let ctrl = |code| key(code, KeyModifiers::CONTROL, KeyEventKind::Press);
        assert_eq!(
            handler.key_to_event(ctrl(KeyCode::Char('c'))),
            Some(InputEvent::Pressed(InputAction::Hold))
        );
        assert_eq!(
            handler.key_to_event(ctrl(KeyCode::Left)),
            Some(InputEvent::Pressed(InputAction::MoveLeft))
        );

        // With Ctrl unbound, Ctrl+C still quits.
        let controls: Controls =
            serde_json::from_str(r#"{"rotate_counterclockwise": ["z"]}"#).unwrap();
        let mut handler = InputHandler::new(controls);
        handler.set_modifier_keys(true);
        assert_eq!(
            handler.key_to_event(ctrl(KeyCode::Char('c'))),
            Some(InputEvent::Pressed(InputAction::Quit))
        );
    }

    #[test]
    fn test_remapped_keys_replace_the_defaults() {
        let controls: Controls =
            serde_json::from_str(r#"{"move_left": ["a"], "move_right": ["d"], "hold": ["tab"]}"#)
                .unwrap();
        let handler = InputHandler::new(controls);
        assert_eq!(
            handler.key_to_action(KeyCode::Char('A')),
            Some(InputAction::MoveLeft)
        );
        assert_eq!(
            handler.key_to_action(KeyCode::Char('d')),
            Some(InputAction::MoveRight)
        );
        assert_eq!(handler.key_to_action(KeyCode::Tab), Some(InputAction::Hold));
        assert_eq!(handler.key_to_action(KeyCode::Left), None);
        assert_eq!(handler.key_to_action(KeyCode::Char('c')), None);
        assert_eq!(
            handler.key_to_action(KeyCode::Char('x')),
            Some(InputAction::RotateClockwise)
        );
    }

    #[test]
    fn test_key_capture_takes_any_bindable_key_including_shift_and_ctrl_alone() {
        let press = |code, modifiers| key_to_capture(key(code, modifiers, KeyEventKind::Press));
        let none = KeyModifiers::NONE;
        let cases = [
            (KeyCode::Char('q'), none, Key::Char('q')),
            (KeyCode::Char('A'), KeyModifiers::SHIFT, Key::Char('a')),
            (KeyCode::Char(' '), none, Key::Char(' ')),
            (KeyCode::Enter, none, Key::Enter),
            (KeyCode::Backspace, none, Key::Backspace),
            (KeyCode::Up, none, Key::Up),
            (KeyCode::F(5), none, Key::F(5)),
            (
                KeyCode::Modifier(ModifierKeyCode::LeftShift),
                KeyModifiers::SHIFT,
                Key::Shift,
            ),
            (
                KeyCode::Modifier(ModifierKeyCode::RightControl),
                KeyModifiers::CONTROL,
                Key::Ctrl,
            ),
        ];
        for (code, modifiers, bound) in cases {
            assert_eq!(
                press(code, modifiers),
                Some(KeyCapture::Key(bound)),
                "{code:?}"
            );
        }
        assert_eq!(press(KeyCode::Esc, none), Some(KeyCapture::Cancel));
        assert_eq!(
            press(KeyCode::Char('c'), KeyModifiers::CONTROL),
            Some(KeyCapture::Quit)
        );
        assert_eq!(press(KeyCode::Char('x'), KeyModifiers::CONTROL), None);
        assert_eq!(press(KeyCode::Char('x'), KeyModifiers::ALT), None);
        assert_eq!(press(KeyCode::Home, none), None);
        for kind in [KeyEventKind::Release, KeyEventKind::Repeat] {
            assert_eq!(key_to_capture(key(KeyCode::Char('x'), none, kind)), None);
        }
    }

    #[test]
    fn test_menu_keys() {
        let press = |code| key(code, KeyModifiers::NONE, KeyEventKind::Press);
        let cases = [
            (KeyCode::Up, MenuInput::Up),
            (KeyCode::Down, MenuInput::Down),
            (KeyCode::Left, MenuInput::Left),
            (KeyCode::Right, MenuInput::Right),
            (KeyCode::Enter, MenuInput::Select),
            (KeyCode::Char(' '), MenuInput::Select),
            (KeyCode::Esc, MenuInput::Back),
            (KeyCode::Backspace, MenuInput::Remove),
            (KeyCode::Delete, MenuInput::Remove),
            (KeyCode::Char('q'), MenuInput::Quit),
            (KeyCode::Char('Q'), MenuInput::Quit),
        ];
        for (code, input) in cases {
            assert_eq!(key_to_menu_input(press(code)), Some(input), "{code:?}");
        }
    }

    #[test]
    fn test_play_keys_do_nothing_in_the_menu() {
        let press = |code| key(code, KeyModifiers::NONE, KeyEventKind::Press);
        for c in ['x', 'z', 'c', 'h', 'p', '2', '8'] {
            assert_eq!(key_to_menu_input(press(KeyCode::Char(c))), None, "{c}");
        }
    }

    #[test]
    fn test_menu_ignores_releases_and_repeats() {
        for kind in [KeyEventKind::Release, KeyEventKind::Repeat] {
            let event = key(KeyCode::Enter, KeyModifiers::NONE, kind);
            assert_eq!(key_to_menu_input(event), None);
        }
    }

    #[test]
    fn test_ctrl_c_quits_the_menu_and_other_ctrl_keys_do_nothing() {
        let ctrl = |c| key(KeyCode::Char(c), KeyModifiers::CONTROL, KeyEventKind::Press);
        assert_eq!(key_to_menu_input(ctrl('c')), Some(MenuInput::Quit));
        assert_eq!(key_to_menu_input(ctrl('q')), None);
    }

    #[test]
    fn test_text_keys_type_letters_and_digits_including_shifted_ones() {
        let cases = [
            (KeyCode::Char('a'), KeyModifiers::NONE, TextInput::Char('a')),
            (
                KeyCode::Char('A'),
                KeyModifiers::SHIFT,
                TextInput::Char('A'),
            ),
            (KeyCode::Char('7'), KeyModifiers::NONE, TextInput::Char('7')),
            (KeyCode::Char('q'), KeyModifiers::NONE, TextInput::Char('q')),
            (KeyCode::Enter, KeyModifiers::NONE, TextInput::Enter),
            (KeyCode::Backspace, KeyModifiers::NONE, TextInput::Backspace),
            (KeyCode::Char('c'), KeyModifiers::CONTROL, TextInput::Quit),
        ];
        for (code, modifiers, input) in cases {
            let event = key(code, modifiers, KeyEventKind::Press);
            assert_eq!(key_to_text_input(event), Some(input), "{code:?}");
        }
    }

    #[test]
    fn test_text_keys_repeat_but_ignore_releases_other_ctrl_keys_and_arrows() {
        let repeat = key(KeyCode::Backspace, KeyModifiers::NONE, KeyEventKind::Repeat);
        assert_eq!(key_to_text_input(repeat), Some(TextInput::Backspace));
        let ignored = [
            key(
                KeyCode::Char('a'),
                KeyModifiers::NONE,
                KeyEventKind::Release,
            ),
            key(
                KeyCode::Char('z'),
                KeyModifiers::CONTROL,
                KeyEventKind::Press,
            ),
            key(KeyCode::Left, KeyModifiers::NONE, KeyEventKind::Press),
            key(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Press),
        ];
        for event in ignored {
            assert_eq!(key_to_text_input(event), None, "{event:?}");
        }
    }

    #[test]
    fn test_event_kinds() {
        let handler = InputHandler::default();
        let event = |kind| key(KeyCode::Left, KeyModifiers::NONE, kind);
        assert_eq!(
            handler.key_to_event(event(KeyEventKind::Press)),
            Some(InputEvent::Pressed(InputAction::MoveLeft))
        );
        assert_eq!(
            handler.key_to_event(event(KeyEventKind::Release)),
            Some(InputEvent::Released(InputAction::MoveLeft))
        );
        assert_eq!(handler.key_to_event(event(KeyEventKind::Repeat)), None);
    }

    #[test]
    fn test_repeat_guard_catches_a_run_of_system_repeats_but_not_slower_presses() {
        let mut guard = RepeatGuard::default();
        let ms = Duration::from_millis;
        assert!(!guard.is_repeat(InputAction::HardDrop, ms(0)));
        // The first repeat after the system's delay looks like a new press.
        assert!(!guard.is_repeat(InputAction::HardDrop, ms(500)));
        for time in [530, 560, 590, 700] {
            assert!(guard.is_repeat(InputAction::HardDrop, ms(time)), "{time}");
        }
        assert!(!guard.is_repeat(InputAction::HardDrop, ms(700) + REPEAT_GAP));
        // Each key is guarded on its own.
        assert!(!guard.is_repeat(InputAction::Hold, ms(820)));
    }

    #[test]
    fn test_repeat_guard_trusts_a_press_after_a_release() {
        let mut guard = RepeatGuard::default();
        assert!(!guard.is_repeat(InputAction::RotateClockwise, Duration::ZERO));
        guard.release(InputAction::RotateClockwise);
        assert!(!guard.is_repeat(InputAction::RotateClockwise, Duration::ZERO));
    }

    #[test]
    fn test_only_moves_and_soft_drop_repeat_when_held() {
        use InputAction::*;
        for action in [MoveLeft, MoveRight, MoveDown] {
            assert!(action.repeats_when_held(), "{action:?}");
        }
        for action in [
            RotateClockwise,
            RotateCounterClockwise,
            HardDrop,
            Hold,
            Pause,
            ToggleHelp,
            Quit,
        ] {
            assert!(!action.repeats_when_held(), "{action:?}");
        }
    }

    #[test]
    fn test_auto_repeat_waits_for_delay_then_repeats() {
        let mut repeat = AutoRepeat::new(MS_300, MS_50);
        repeat.press(1);
        assert_eq!(repeat.update(Duration::from_millis(299)), (1, 0));
        assert_eq!(repeat.update(Duration::from_millis(1)), (1, 1));
        assert_eq!(repeat.update(Duration::from_millis(49)), (1, 0));
        assert_eq!(repeat.update(Duration::from_millis(1)), (1, 1));
    }

    #[test]
    fn test_auto_repeat_catches_up_after_long_frame() {
        let mut repeat = AutoRepeat::new(MS_300, MS_50);
        repeat.press(-1);
        assert_eq!(repeat.update(Duration::from_millis(420)), (-1, 3));
        assert_eq!(repeat.update(Duration::from_millis(30)), (-1, 1));
    }

    #[test]
    fn test_auto_repeat_crosses_matrix_in_about_half_a_second() {
        let mut repeat = AutoRepeat::new(MS_300, MS_50);
        repeat.press(1);
        let (_, moves) = repeat.update(MS_300 + Duration::from_millis(500));
        assert_eq!(moves, 11);
    }

    #[test]
    fn test_release_stops_auto_repeat() {
        let mut repeat = AutoRepeat::new(MS_300, MS_50);
        repeat.press(1);
        repeat.release(1);
        assert_eq!(repeat.update(Duration::from_secs(5)), (0, 0));
    }

    #[test]
    fn test_opposite_press_takes_over_with_fresh_delay() {
        let mut repeat = AutoRepeat::new(MS_300, MS_50);
        repeat.press(1);
        repeat.update(Duration::from_millis(400));
        repeat.press(-1);
        assert_eq!(repeat.update(Duration::from_millis(299)), (-1, 0));
        assert_eq!(repeat.update(Duration::from_millis(1)), (-1, 1));
    }

    #[test]
    fn test_release_hands_back_to_held_direction_with_delay() {
        let mut repeat = AutoRepeat::new(MS_300, MS_50);
        repeat.press(1);
        repeat.press(-1);
        repeat.release(-1);
        assert_eq!(repeat.update(Duration::from_millis(299)), (1, 0));
        assert_eq!(repeat.update(Duration::from_millis(1)), (1, 1));
    }

    #[test]
    fn test_releasing_inactive_direction_changes_nothing() {
        let mut repeat = AutoRepeat::new(MS_300, MS_50);
        repeat.press(1);
        repeat.press(-1);
        repeat.release(1);
        assert_eq!(repeat.update(MS_300), (-1, 1));
    }
}
