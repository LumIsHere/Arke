// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Pointer-only permanent deletion; fake files and the virtual executor clock.

use super::*;

/// Releases `key`, which `simulate_keystrokes` (a press only) doesn't send.
pub(super) fn release(cx: &mut VisualTestContext, key: &'static str) {
    let keystroke = gpui::Keystroke::parse(key).unwrap();
    cx.update(|window, cx| {
        window.dispatch_event(
            gpui::PlatformInput::KeyUp(gpui::KeyUpEvent { keystroke }),
            cx,
        );
    });
    cx.run_until_parked();
}

/// A folder of `a.txt` and `b.txt`, the cursor on `a.txt`.
fn folder(cx: &mut TestAppContext) -> (Entity<Explorer>, Arc<FakeShell>, &mut VisualTestContext) {
    let fs = FakeFs::new();
    let dir_path = Path::new(r"C:\d");
    fs.insert_dir(dir_path, vec![file("a.txt", 1), file("b.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    apply_to_fake_fs(&fs, &shell);
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\d");
    wait_until(cx, &view, "load", loaded(r"C:\d"));
    wait_watcher(&fs, dir_path);
    (view, shell, cx)
}

fn asking(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> bool {
    view.update(cx, |v, _| v.confirm_title().is_some())
}

/// Shift+Delete cuts in the rename box (#2742), so the command itself asks over a rename.
fn ask_over_the_rename(view: &Entity<Explorer>, cx: &mut VisualTestContext) {
    cx.simulate_keystrokes("f2");
    assert!(view.update(cx, |v, _| v.renaming.is_some()), "renaming");
    cx.dispatch_action(crate::explorer::ops::DeletePermanently);
    cx.run_until_parked();
    assert!(asking(view, cx), "the dialog is open over the rename");
}

fn quick_look_open(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> bool {
    view.update(cx, |v, _| v.quick_look.open)
}

fn purged_a() -> [FileOp; 1] {
    [FileOp::Delete {
        paths: vec![Path::new(r"C:\d").join("a.txt")],
        recycle: false,
    }]
}

pub(super) fn click_delete_button(cx: &mut VisualTestContext, id: &'static str) {
    cx.run_until_parked();
    let button = cx.debug_bounds(id).expect("confirmation button is drawn");
    cx.simulate_click(button.center(), gpui::Modifiers::none());
    cx.run_until_parked();
}

pub(super) fn ready_small_delete(view: &Entity<Explorer>, cx: &mut VisualTestContext) {
    wait_until(cx, view, "delete classified", |v| v.delete_classified());
    cx.executor().advance_clock(Duration::from_secs(2));
    cx.run_until_parked();
}

pub(super) fn confirm_small_delete(view: &Entity<Explorer>, cx: &mut VisualTestContext) {
    ready_small_delete(view, cx);
    click_delete_button(cx, "confirm-ok");
}

#[gpui::test]
fn single_delete_waits_then_accepts_only_a_pointer(cx: &mut TestAppContext) {
    let (view, shell, cx) = folder(cx);
    cx.simulate_keystrokes("down shift-delete");
    wait_until(cx, &view, "classified", |v| v.delete_classified());
    assert_eq!(
        view.update(cx, |v, _| v.confirm_delete_count()),
        Some(t!("confirm.delete_count", count = "1").into_owned())
    );
    cx.executor().advance_clock(Duration::from_millis(1999));
    click_delete_button(cx, "confirm-ok");
    assert!(shell.ops().is_empty());
    cx.executor().advance_clock(Duration::from_millis(1));
    cx.run_until_parked();
    cx.simulate_keystrokes("enter shift-enter y shift-y space");
    release(cx, "space");
    assert!(asking(&view, cx));
    assert!(shell.ops().is_empty());
    click_delete_button(cx, "confirm-ok");
    wait_until(cx, &view, "purged", |v| names(v) == ["b.txt"]);
    assert_eq!(shell.ops(), purged_a());
}

#[gpui::test]
fn permanent_delete_over_a_rename_owns_the_keyboard(cx: &mut TestAppContext) {
    let (view, shell, cx) = folder(cx);
    cx.simulate_keystrokes("down");
    ask_over_the_rename(&view, cx);
    cx.simulate_keystrokes("enter y space");
    release(cx, "space");
    assert!(asking(&view, cx));
    assert!(!quick_look_open(&view, cx));
    cx.simulate_keystrokes("escape");
    assert!(!asking(&view, cx));
    assert!(shell.ops().is_empty());
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn hundred_empty_files_need_three_clicks_and_a_final_wait(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let root = Path::new(r"C:\bulk");
    fs.insert_dir(root, vec![dir("folder")]);
    fs.insert_dir(
        root.join("folder"),
        (0..100).map(|i| file(&format!("{i}.txt"), 0)).collect(),
    );
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), root.to_str().unwrap());
    wait_until(cx, &view, "load", loaded(root.to_str().unwrap()));
    cx.simulate_keystrokes("down shift-delete");
    wait_until(cx, &view, "classified", |v| v.delete_classified());
    assert_eq!(
        view.update(cx, |v, _| v.confirm_delete_count()),
        Some(t!("confirm.delete_count", count = "100").into_owned())
    );
    click_delete_button(cx, "confirm-ok");
    click_delete_button(cx, "confirm-ok");
    click_delete_button(cx, "confirm-ok");
    assert!(asking(&view, cx));
    assert!(shell.ops().is_empty());
    cx.executor().advance_clock(Duration::from_secs(2));
    cx.run_until_parked();
    cx.simulate_keystrokes("y enter space");
    release(cx, "space");
    assert!(asking(&view, cx));
    assert!(shell.ops().is_empty());
    click_delete_button(cx, "confirm-ok");
    wait_shell_in(cx, "one permanent delete", || shell.ops().len() == 1);
    assert_eq!(
        shell.ops(),
        [FileOp::Delete {
            paths: vec![root.join("folder")],
            recycle: false
        }]
    );
}
