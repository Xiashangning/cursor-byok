use super::*;

#[test]
fn normal_and_repeated_quit_acquire_cleanup_once() {
    let mut exit = DesktopExit::default();
    assert!(exit.running());
    assert!(exit.request(0));
    assert!(!exit.ready());
    assert!(!exit.request(0));
    exit.complete(false);
    assert!(exit.ready());
    assert!(!exit.request(0));
    assert_eq!(exit.exit_code(), ExitCode::SUCCESS);
}

#[test]
fn explicit_error_is_not_erased_by_later_normal_quit() {
    let mut exit = DesktopExit::default();
    assert!(exit.request(7));
    assert!(!exit.request(0));
    exit.complete(false);
    assert_eq!(exit.exit_code(), ExitCode::from(7));
}

#[test]
fn incomplete_or_failed_cleanup_cannot_report_success() {
    let mut exit = DesktopExit::default();
    assert!(exit.request(0));
    assert_eq!(exit.exit_code(), ExitCode::FAILURE);
    assert!(!exit.ready());
    exit.complete(true);
    assert!(exit.ready());
    assert_eq!(exit.exit_code(), ExitCode::FAILURE);
}
