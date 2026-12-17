// SPDX-License-Identifier: MIT
//! Pure packaging invariants that need neither Windows nor Inno Setup.

const INSTALLER: &str = include_str!("../packaging/windows/warp-scribe.iss");

#[test]
fn windows_installer_is_per_user_and_requires_both_executables_and_notices() {
    assert!(INSTALLER.contains("PrivilegesRequired=lowest"));
    assert!(INSTALLER.contains("DefaultDirName={localappdata}\\Programs\\Warp Scribe"));
    for required in [
        "Source: \"{#MySourceDir}\\{#MyAppExeName}\"",
        "Source: \"{#MySourceDir}\\{#MyCliExeName}\"",
        "Source: \"{#MySourceDir}\\LICENSE\"",
        "Source: \"{#MySourceDir}\\NOTICE\"",
        "Source: \"{#MySourceDir}\\warp-scribe.ico\"",
        "Source: \"{#MySourceDir}\\README.txt\"",
    ] {
        assert!(
            INSTALLER.contains(required),
            "installer is missing required payload: {required}"
        );
    }
}

#[test]
fn windows_installer_removes_only_the_apps_autostart_value_on_uninstall() {
    // The app creates HKCU Run\WarpScribe while autostart is enabled. A
    // [Registry] entry with uninsdeletevalue would also create that value at
    // install time, so cleanup must be an uninstall-only Code action.
    assert!(
        INSTALLER.contains("procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);")
    );
    assert!(INSTALLER.contains("if CurUninstallStep = usUninstall then"));
    assert!(INSTALLER.contains(
        "RegDeleteValue(HKCU, 'Software\\Microsoft\\Windows\\CurrentVersion\\Run', 'WarpScribe');"
    ));
    assert!(
        !INSTALLER
            .lines()
            .any(|line| line.trim_start().starts_with("Root: HKCU;")),
        "installer must not pre-create the app-owned Run value"
    );
}
