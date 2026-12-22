//! Ported from tests\PKiller.Tests\StopPlannerTests.cs.

mod common;

use pk_core::model::{AppStopTarget, StopAction};
use pk_core::stop_planner::StopPlanner;

#[test]
fn single_graceful_close_needs_no_confirmation() {
    let group = common::app_group("app", "app", true);
    let planner = StopPlanner::default();
    let action = planner.action_for(&group);

    assert_eq!(action, StopAction::GracefulClose);
    assert!(!planner.requires_confirmation(&[AppStopTarget::from_group(&group)], action));
}

#[test]
fn batch_graceful_close_requires_confirmation() {
    let planner = StopPlanner::default();
    let targets = [
        AppStopTarget::from_group(&common::app_group("a", "a", true)),
        AppStopTarget::from_group(&common::app_group("b", "b", true)),
    ];

    assert!(planner.requires_confirmation(&targets, StopAction::GracefulClose));
}

#[test]
fn app_with_no_closeable_window_offers_force_stop_immediately() {
    let group = common::app_group("app", "app", false);
    assert_eq!(StopPlanner::default().action_for(&group), StopAction::ForceStop);
}

#[test]
fn force_stop_always_requires_confirmation() {
    let group = common::app_group("app", "app", true);
    assert!(
        StopPlanner::default().requires_confirmation(
            &[AppStopTarget::from_group(&group)],
            StopAction::ForceStop
        )
    );
}

#[test]
fn force_stop_confirmation_names_every_app_and_warns_about_unsaved_work() {
    let targets = [
        AppStopTarget::from_group(&common::app_group("notepad", "notepad", true)),
        AppStopTarget::from_group(&common::app_group("word", "word", true)),
    ];

    let message = StopPlanner::default().confirmation_message(&targets, StopAction::ForceStop);

    assert!(message.contains("notepad"));
    assert!(message.contains("word"));
    assert!(message.contains("unsaved work"));
}

#[test]
fn graceful_batch_confirmation_names_the_exact_apps_affected() {
    let targets = [
        AppStopTarget::from_group(&common::app_group("chrome", "chrome", true)),
        AppStopTarget::from_group(&common::app_group("spotify", "spotify", true)),
    ];

    let message = StopPlanner::default().confirmation_message(&targets, StopAction::GracefulClose);

    assert!(message.contains("chrome"));
    assert!(message.contains("spotify"));
    assert!(!message.contains("unsaved work"));
}