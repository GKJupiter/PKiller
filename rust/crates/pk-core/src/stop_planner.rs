//! Decides which action an app row offers and what the user must confirm before it runs.
//! Ported from PKiller.Core\Services\StopPlanner.cs. Message strings are verbatim so the UI
//! keeps behaving identically after the port.

use crate::model::{AppGroup, AppStopTarget, StopAction};

#[derive(Clone, Copy, Debug, Default)]
pub struct StopPlanner;

impl StopPlanner {
    /// Apps with no closeable window offer force-stop immediately.
    pub fn action_for(&self, group: &AppGroup) -> StopAction {
        if group.has_closeable_window {
            StopAction::GracefulClose
        } else {
            StopAction::ForceStop
        }
    }

    /// A single graceful close needs no confirmation. Batch graceful close and any force-stop do.
    pub fn requires_confirmation(&self, targets: &[AppStopTarget], action: StopAction) -> bool {
        if targets.is_empty() {
            return false;
        }
        action == StopAction::ForceStop || targets.len() > 1
    }

    /// Names the exact apps affected and always states the unsaved-work risk for force-stop.
    pub fn confirmation_message(&self, targets: &[AppStopTarget], action: StopAction) -> String {
        let mut out = String::new();

        if action == StopAction::ForceStop {
            out.push_str(&if targets.len() == 1 {
                format!("Force stop {}?", targets[0].display_name)
            } else {
                format!("Force stop {} apps?", targets.len())
            });
            out.push_str(" This will end the process tree immediately and may lose unsaved work.");
        } else {
            out.push_str(&if targets.len() == 1 {
                format!("Close {}?", targets[0].display_name)
            } else {
                format!("Close {} apps?", targets.len())
            });
            out.push_str(" Each app is asked to close normally.");
        }

        // C# used StringBuilder.AppendLine() (Environment.NewLine on Windows).
        out.push_str("\r\n");
        out.push_str("Apps affected: ");
        let names: Vec<&str> = targets.iter().map(|t| t.display_name.as_str()).collect();
        out.push_str(&names.join(", "));

        out
    }
}