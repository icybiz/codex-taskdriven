//! Selection of the work-phase routing mode.

use super::*;

impl App {
    pub(super) async fn select_taskdriven(&mut self, app_server: &mut AppServerSession) {
        match self.chat_widget.set_taskdriven_enabled(true) {
            Ok(mode) => self.apply_taskdriven_mode(app_server, mode).await,
            Err(error) => self.chat_widget.add_error_message(error),
        }
    }
}
