//! The terminal layer: a child in a pty, the emulator that holds its screen, and the widget that draws a pane.

pub mod pty;
pub mod render_writer;
pub mod screen_status;
pub mod turn_status;
pub mod view;

pub use pty::Pty;
pub use render_writer::FrameSink;
pub use screen_status::ScreenStatus;
pub use view::TerminalView;
