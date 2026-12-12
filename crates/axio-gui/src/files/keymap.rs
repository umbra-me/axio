#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum VimMode {
    #[default]
    Normal,
    Insert,
    Visual,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Vim {
    pub(crate) mode: VimMode,
    pending_delete: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Key {
    Text(char),
    Ctrl(char),
    Escape,
    Arrow(Motion),
    CtrlShiftBackspace,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Motion {
    Left,
    Down,
    Up,
    Right,
    LineStart,
    LineEnd,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    Move(Motion),
    Extend(Motion),
    Insert(char),
    DeleteLine,
    Undo,
    Redo,
}

impl Vim {
    /// Motions and selection are interpreted by the editor using its own cursor.
    pub(crate) fn key(mut self, key: Key) -> (Self, Option<Action>) {
        use Action::{DeleteLine, Extend, Insert, Move, Redo, Undo};
        use Key::{Arrow, Ctrl, Escape, Text};
        use VimMode::{Insert as InsertMode, Normal, Visual};

        let pending = std::mem::take(&mut self.pending_delete);
        let action = match (self.mode, key) {
            (_, Escape) => {
                self.mode = Normal;
                None
            }
            (InsertMode, Text(ch)) => Some(Insert(ch)),
            (InsertMode, Arrow(motion)) => Some(Move(motion)),
            (InsertMode, _) => None,
            (Normal, Text('i')) => {
                self.mode = InsertMode;
                None
            }
            (Normal, Text('v')) => {
                self.mode = Visual;
                None
            }
            (Visual, Text('v')) => {
                self.mode = Normal;
                None
            }
            (Normal, Text('d')) if pending => Some(DeleteLine),
            (Normal, Text('d')) => {
                self.pending_delete = true;
                None
            }
            (Normal, Text('u')) => Some(Undo),
            (Normal, Ctrl('r')) => Some(Redo),
            (Visual, key) => vim_motion(key).map(Extend),
            (Normal, key) => vim_motion(key).map(Move),
        };
        (self, action)
    }
}

fn vim_motion(key: Key) -> Option<Motion> {
    use Key::{Arrow, Text};
    use Motion::{Down, Left, LineEnd, LineStart, Right, Up};
    match key {
        Arrow(motion) => Some(motion),
        Text('h') => Some(Left),
        Text('j') => Some(Down),
        Text('k') => Some(Up),
        Text('l') => Some(Right),
        Text('0') => Some(LineStart),
        Text('$') => Some(LineEnd),
        _ => None,
    }
}

pub(crate) fn emacs(key: Key) -> Option<Action> {
    use Action::{DeleteLine, Insert, Move, Redo, Undo};
    use Key::{Arrow, Ctrl, CtrlShiftBackspace, Text};
    use Motion::{Down, Left, LineEnd, LineStart, Right, Up};
    match key {
        Arrow(motion) => Some(Move(motion)),
        Ctrl('b') => Some(Move(Left)),
        Ctrl('n') => Some(Move(Down)),
        Ctrl('p') => Some(Move(Up)),
        Ctrl('f') => Some(Move(Right)),
        Ctrl('a') => Some(Move(LineStart)),
        Ctrl('e') => Some(Move(LineEnd)),
        CtrlShiftBackspace => Some(DeleteLine),
        Ctrl('/' | '_') => Some(Undo),
        Ctrl('?') => Some(Redo),
        Text(ch) => Some(Insert(ch)),
        _ => None,
    }
}
