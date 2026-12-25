//! Setup, optional LockDown Browser MSI hand-off, registration, and uninstall
//! entry point for Hulk-Smash.
//!
//! Setup runs at the user's normal token. Only `msiexec.exe` is launched
//! elevated, through `ShellExecuteExW("runas", ...)`. The shared uninstall
//! routine lives in `shared.rs` and is also used by `hulk-helper.exe
//! --uninstall`.

use std::ffi::OsString;
use std::fs;
use std::process::ExitCode;
use std::time::Duration;

use crate::shared::{
    self, MSG_HELPER_PAYLOAD_MISSING, MSG_INSTALL_FOLDER_FAILED, MSG_INSTALL_SUCCESS,
    MSG_LAUNCH_FAILED, MSG_LDB_INSTALLING, MSG_LDB_MSI_FAILED_ADVICE, MSG_LDB_MSI_FAILED_PREFIX,
    MSG_LDB_MSI_LAUNCH_FAILED, MSG_LDB_MSI_MISSING, MSG_LDB_MSI_STAGE_FAILED,
    MSG_LDB_MSI_TIMED_OUT, MSG_LOCALAPPDATA_UNAVAILABLE, MSG_REGISTRATION_FAILED,
    MSG_SHORTCUT_FAILED, MSG_STAGE_FILES_FAILED, MsiOutcome, NoticeKind, SetupHost, SystemHost,
};

/// Feature toggle for Respondus LockDown Browser.
///
/// Disabled by default so setup completes with just Hulk-Smash. To require and
/// install LockDown Browser again, set this to `true` and rebuild with the MSI
/// embedded (see `scripts/build-release.ps1 -MsiPath ...`).
pub const INSTALL_LOCKDOWN_BROWSER: bool = false;

/// Parses the command line and runs setup or the shared uninstall routine.
pub fn run() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let mut host = SystemHost;
    shared::exit_code(run_with_host(&args, &mut host))
}

fn run_with_host(args: &[OsString], host: &mut dyn SetupHost) -> bool {
    let quiet = shared::quiet_requested(args);
    if shared::uninstall_requested(args) {
        shared::run_uninstall(quiet, host)
    } else {
        run_install(quiet, host)
    }
}

fn run_install(quiet: bool, host: &mut dyn SetupHost) -> bool {
    install_with_ldb(quiet, host, INSTALL_LOCKDOWN_BROWSER)
}

#[cfg(test)]
fn run_install_with_ldb(
    quiet: bool,
    host: &mut dyn SetupHost,
    install_lockdown_browser: bool,
) -> bool {
    install_with_ldb(quiet, host, install_lockdown_browser)
}

fn install_with_ldb(quiet: bool, host: &mut dyn SetupHost, install_lockdown_browser: bool) -> bool {
    match perform_install(host, quiet, install_lockdown_browser) {
        Ok(()) => {
            if !quiet {
                host.notify(NoticeKind::Information, MSG_INSTALL_SUCCESS);
            }
            true
        }
        Err(message) => {
            if !quiet {
                host.notify(NoticeKind::Error, &message);
            }
            false
        }
    }
}

fn perform_install(
    host: &mut dyn SetupHost,
    quiet: bool,
    lockdown_browser_enabled: bool,
) -> Result<(), String> {
    let local_app_data = host
        .local_app_data()
        .map_err(|_| MSG_LOCALAPPDATA_UNAVAILABLE.to_owned())?;
    let root = shared::install_root(&local_app_data);
    let app = shared::app_dir(&local_app_data);
    let data = shared::data_dir(&local_app_data);
    fs::create_dir_all(&root)
        .and_then(|_| fs::create_dir_all(&app))
        .and_then(|_| fs::create_dir_all(&data))
        .map_err(|_| MSG_INSTALL_FOLDER_FAILED.to_owned())?;

    host.stop_running_helper();

    if !host.resource_exists(shared::RESOURCE_ID_HELPER) {
        return Err(MSG_HELPER_PAYLOAD_MISSING.to_owned());
    }
    let helper = shared::helper_path(&local_app_data);
    if !stage_payload(host, shared::RESOURCE_ID_HELPER, &helper) {
        return Err(MSG_STAGE_FILES_FAILED.to_owned());
    }

    // RCDATA 102 is optional at build time. When absent, leave no loader in a
    // fresh install; the helper reports the missing WebView2 loader at runtime.
    if host.resource_exists(shared::RESOURCE_ID_WEBVIEW2_LOADER) {
        let loader = shared::loader_path(&local_app_data);
        if !stage_payload(host, shared::RESOURCE_ID_WEBVIEW2_LOADER, &loader) {
            return Err(MSG_STAGE_FILES_FAILED.to_owned());
        }
    }

    // LockDown Browser is optional and disabled by default. It only runs when
    // the toggle is enabled, the MSI payload is embedded, and the browser is
    // not already installed. Otherwise proceed directly with Hulk-Smash.
    if lockdown_browser_enabled
        && host.resource_exists(shared::RESOURCE_ID_LDB_MSI)
        && !lockdown_browser_present(host)
    {
        install_lockdown_browser(host, quiet)?;
    }

    let desktop_shortcut = host
        .desktop_shortcut_path()
        .map_err(|_| MSG_SHORTCUT_FAILED.to_owned())?;
    let start_menu_shortcut = host
        .start_menu_shortcut_path()
        .map_err(|_| MSG_SHORTCUT_FAILED.to_owned())?;
    host.create_shortcut(&desktop_shortcut, &helper, &app, shared::PRODUCT_NAME)
        .map_err(|_| MSG_SHORTCUT_FAILED.to_owned())?;
    host.create_shortcut(&start_menu_shortcut, &helper, &app, shared::PRODUCT_NAME)
        .map_err(|_| MSG_SHORTCUT_FAILED.to_owned())?;

    host.write_run_entry(&helper)
        .map_err(|_| MSG_REGISTRATION_FAILED.to_owned())?;
    host.write_uninstall_entry(&helper)
        .map_err(|_| MSG_REGISTRATION_FAILED.to_owned())?;

    host.launch_helper(&helper, &app)
        .map_err(|_| MSG_LAUNCH_FAILED.to_owned())?;
    Ok(())
}

fn lockdown_browser_present(host: &dyn SetupHost) -> bool {
    host.lockdown_browser_paths()
        .iter()
        .any(|path| path.exists())
}

fn install_lockdown_browser(host: &mut dyn SetupHost, quiet: bool) -> Result<(), String> {
    if !host.resource_exists(shared::RESOURCE_ID_LDB_MSI) {
        return Err(MSG_LDB_MSI_MISSING.to_owned());
    }

    let msi_path = shared::temp_msi_path(&host.temp_dir());
    if !stage_payload(host, shared::RESOURCE_ID_LDB_MSI, &msi_path) {
        let _ = fs::remove_file(&msi_path);
        return Err(MSG_LDB_MSI_STAGE_FAILED.to_owned());
    }

    if !quiet {
        host.notify(NoticeKind::Information, MSG_LDB_INSTALLING);
    }

    let outcome = host.run_elevated_msi(&msi_path, quiet);
    // Success or failure, the temporary MSI is removed after the attempt. If
    // msiexec timed out and still holds the file, cleanup fails and the temp
    // file remains, matching the documented cleanup rule.
    let _ = fs::remove_file(&msi_path);

    match outcome {
        Ok(MsiOutcome::Succeeded) => Ok(()),
        Ok(MsiOutcome::Failed(exit_code)) => Err(format!(
            "{MSG_LDB_MSI_FAILED_PREFIX} (msiexec exit code {exit_code}). {MSG_LDB_MSI_FAILED_ADVICE}"
        )),
        Ok(MsiOutcome::TimedOut) => Err(MSG_LDB_MSI_TIMED_OUT.to_owned()),
        Err(detail) => Err(format!(
            "{MSG_LDB_MSI_LAUNCH_FAILED} {detail} {MSG_LDB_MSI_FAILED_ADVICE}"
        )),
    }
}

fn stage_payload(
    host: &mut dyn SetupHost,
    resource_id: u32,
    destination: &std::path::Path,
) -> bool {
    for attempt in 0..shared::STAGE_ATTEMPTS {
        if host.write_resource(resource_id, destination).is_ok() {
            return true;
        }
        if attempt + 1 < shared::STAGE_ATTEMPTS {
            host.sleep(Duration::from_millis(shared::STAGE_RETRY_DELAY_MS));
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, VecDeque};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_SANDBOX: AtomicU64 = AtomicU64::new(0);

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct ShortcutRecord {
        target: PathBuf,
        working_dir: PathBuf,
        description: String,
    }

    struct FakeHost {
        root: PathBuf,
        local_app_data: Option<PathBuf>,
        desktop_dir: PathBuf,
        start_menu_dir: PathBuf,
        legacy_shortcut: PathBuf,
        lockdown_paths: Vec<PathBuf>,
        temp_dir: PathBuf,
        resources: BTreeMap<u32, Vec<u8>>,
        events: Vec<String>,
        notices: Vec<(NoticeKind, String)>,
        shortcuts: BTreeMap<PathBuf, ShortcutRecord>,
        run_entry: Option<PathBuf>,
        uninstall_entry: Option<PathBuf>,
        sleeps: Vec<Duration>,
        write_attempts: BTreeMap<u32, usize>,
        write_failures_remaining: BTreeMap<u32, usize>,
        msi_outcomes: VecDeque<Result<MsiOutcome, String>>,
        msi_launches: Vec<(PathBuf, Vec<u8>)>,
        msi_quiet: Vec<bool>,
        helper_launches: Vec<(PathBuf, PathBuf)>,
        self_delete_calls: Vec<PathBuf>,
        current_exe: PathBuf,
        stop_calls: usize,
        shortcut_error: bool,
        registration_error: bool,
        launch_error: bool,
        schedule_error: bool,
        fail_delete_shortcut: bool,
        fail_delete_run: bool,
        fail_delete_uninstall: bool,
    }

    impl FakeHost {
        fn new(name: &str) -> Self {
            let id = NEXT_SANDBOX.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!(
                "hulk-smash-test-{}-{}-{}",
                std::process::id(),
                id,
                name
            ));
            let _ = fs::remove_dir_all(&root);
            let local_app_data = root.join("localappdata");
            let desktop_dir = root.join("desktop");
            let start_menu_dir = root.join("startmenu");
            let temp_dir = root.join("temp");
            for directory in [&local_app_data, &desktop_dir, &start_menu_dir, &temp_dir] {
                fs::create_dir_all(directory).expect("create sandbox directory");
            }
            let lockdown_paths = vec![
                root.join("Program Files/Respondus/LockDown Browser/LockDownBrowser.exe"),
                root.join("Program Files (x86)/Respondus/LockDown Browser/LockDownBrowser.exe"),
            ];
            let resources = BTreeMap::from([
                (shared::RESOURCE_ID_HELPER, b"helper-payload".to_vec()),
                (
                    shared::RESOURCE_ID_WEBVIEW2_LOADER,
                    b"loader-payload".to_vec(),
                ),
                (shared::RESOURCE_ID_LDB_MSI, b"msi-payload".to_vec()),
            ]);
            let legacy_shortcut =
                root.join("programdata/Microsoft/Windows/Start Menu/Programs/Hulk-Smash.lnk");
            let current_exe = root.join("setup-source/hulk-setup.exe");
            Self {
                current_exe,
                root,
                local_app_data: Some(local_app_data),
                desktop_dir,
                start_menu_dir,
                legacy_shortcut,
                lockdown_paths,
                temp_dir,
                resources,
                events: Vec::new(),
                notices: Vec::new(),
                shortcuts: BTreeMap::new(),
                run_entry: None,
                uninstall_entry: None,
                sleeps: Vec::new(),
                write_attempts: BTreeMap::new(),
                write_failures_remaining: BTreeMap::new(),
                msi_outcomes: VecDeque::new(),
                msi_launches: Vec::new(),
                msi_quiet: Vec::new(),
                helper_launches: Vec::new(),
                self_delete_calls: Vec::new(),
                stop_calls: 0,
                shortcut_error: false,
                registration_error: false,
                launch_error: false,
                schedule_error: false,
                fail_delete_shortcut: false,
                fail_delete_run: false,
                fail_delete_uninstall: false,
            }
        }

        fn local_data(&self) -> PathBuf {
            self.local_app_data
                .clone()
                .expect("sandbox has LOCALAPPDATA")
        }

        fn installed_root(&self) -> PathBuf {
            shared::install_root(&self.local_data())
        }

        fn installed_app(&self) -> PathBuf {
            shared::app_dir(&self.local_data())
        }

        fn installed_data(&self) -> PathBuf {
            shared::data_dir(&self.local_data())
        }

        fn installed_helper(&self) -> PathBuf {
            shared::helper_path(&self.local_data())
        }

        fn installed_loader(&self) -> PathBuf {
            shared::loader_path(&self.local_data())
        }

        fn desktop_shortcut(&self) -> PathBuf {
            shared::desktop_shortcut_path(&self.desktop_dir)
        }

        fn start_menu_shortcut(&self) -> PathBuf {
            shared::start_menu_shortcut_path(&self.start_menu_dir)
        }

        fn add_lockdown_browser_marker(&self) {
            let marker = &self.lockdown_paths[0];
            fs::create_dir_all(marker.parent().expect("marker has parent"))
                .expect("create marker directory");
            fs::write(marker, b"marker").expect("write marker");
        }

        fn seed_data_and_legacy_shortcut(&self) {
            fs::write(
                self.installed_data().join(shared::DEVICE_KEY_FILE_NAME),
                b"device-key",
            )
            .expect("seed device key");
            fs::write(
                self.installed_data()
                    .join(shared::TELEMETRY_QUEUE_FILE_NAME),
                b"{}\n",
            )
            .expect("seed telemetry queue");
            let legacy_parent = self
                .legacy_shortcut
                .parent()
                .expect("legacy shortcut has parent");
            fs::create_dir_all(legacy_parent).expect("create legacy shortcut directory");
            fs::write(&self.legacy_shortcut, b"legacy").expect("write legacy shortcut");
        }

        fn events_contain(&self, event: &str) -> bool {
            self.events.iter().any(|candidate| candidate == event)
        }

        fn attempts(&self, resource_id: u32) -> usize {
            self.write_attempts.get(&resource_id).copied().unwrap_or(0)
        }
    }

    impl Drop for FakeHost {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    impl SetupHost for FakeHost {
        fn notify(&mut self, kind: NoticeKind, message: &str) {
            self.notices.push((kind, message.to_owned()));
        }

        fn local_app_data(&mut self) -> Result<PathBuf, String> {
            self.local_app_data
                .clone()
                .ok_or_else(|| "LOCALAPPDATA is unavailable".to_owned())
        }

        fn desktop_shortcut_path(&mut self) -> Result<PathBuf, String> {
            Ok(shared::desktop_shortcut_path(&self.desktop_dir))
        }

        fn start_menu_shortcut_path(&mut self) -> Result<PathBuf, String> {
            Ok(shared::start_menu_shortcut_path(&self.start_menu_dir))
        }

        fn legacy_all_users_shortcut_path(&self) -> PathBuf {
            self.legacy_shortcut.clone()
        }

        fn lockdown_browser_paths(&self) -> Vec<PathBuf> {
            self.lockdown_paths.clone()
        }

        fn temp_dir(&self) -> PathBuf {
            self.temp_dir.clone()
        }

        fn sleep(&mut self, duration: Duration) {
            self.sleeps.push(duration);
            self.events.push("sleep".to_owned());
        }

        fn current_exe(&self) -> Result<PathBuf, String> {
            Ok(self.current_exe.clone())
        }

        fn resource_exists(&self, resource_id: u32) -> bool {
            self.resources.contains_key(&resource_id)
        }

        fn write_resource(&mut self, resource_id: u32, destination: &Path) -> Result<(), String> {
            self.events.push(format!("write:{resource_id}"));
            *self.write_attempts.entry(resource_id).or_insert(0) += 1;
            let failures = self
                .write_failures_remaining
                .get_mut(&resource_id)
                .filter(|remaining| **remaining > 0);
            if let Some(remaining) = failures {
                *remaining -= 1;
                return Err(format!("simulated write failure for {resource_id}"));
            }
            let payload = self
                .resources
                .get(&resource_id)
                .ok_or_else(|| format!("missing resource {resource_id}"))?;
            fs::write(destination, payload)
                .map_err(|error| format!("simulated write failed: {error}"))
        }

        fn stop_running_helper(&mut self) {
            self.stop_calls += 1;
            self.events.push("stop".to_owned());
        }

        fn create_shortcut(
            &mut self,
            shortcut: &Path,
            target: &Path,
            working_dir: &Path,
            description: &str,
        ) -> Result<(), String> {
            self.events.push("shortcut".to_owned());
            if self.shortcut_error {
                return Err("simulated shortcut failure".to_owned());
            }
            if let Some(parent) = shortcut.parent() {
                fs::create_dir_all(parent).map_err(|error| error.to_string())?;
            }
            fs::write(shortcut, b"shortcut-placeholder").map_err(|error| error.to_string())?;
            self.shortcuts.insert(
                shortcut.to_path_buf(),
                ShortcutRecord {
                    target: target.to_path_buf(),
                    working_dir: working_dir.to_path_buf(),
                    description: description.to_owned(),
                },
            );
            Ok(())
        }

        fn delete_shortcut(&mut self, shortcut: &Path) -> Result<(), String> {
            self.events
                .push(format!("delete-shortcut:{}", shortcut.display()));
            if self.fail_delete_shortcut {
                return Err("simulated shortcut deletion failure".to_owned());
            }
            match fs::remove_file(shortcut) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(format!("simulated shortcut deletion failed: {error}")),
            }
            self.shortcuts.remove(shortcut);
            Ok(())
        }

        fn write_run_entry(&mut self, helper: &Path) -> Result<(), String> {
            self.events.push("run-entry".to_owned());
            if self.registration_error {
                return Err("simulated Run registration failure".to_owned());
            }
            self.run_entry = Some(helper.to_path_buf());
            Ok(())
        }

        fn write_uninstall_entry(&mut self, helper: &Path) -> Result<(), String> {
            self.events.push("uninstall-entry".to_owned());
            if self.registration_error {
                return Err("simulated uninstall registration failure".to_owned());
            }
            self.uninstall_entry = Some(helper.to_path_buf());
            Ok(())
        }

        fn delete_run_entry(&mut self) -> Result<(), String> {
            self.events.push("delete-run-entry".to_owned());
            if self.fail_delete_run {
                return Err("simulated Run deletion failure".to_owned());
            }
            self.run_entry = None;
            Ok(())
        }

        fn delete_uninstall_entry(&mut self) -> Result<(), String> {
            self.events.push("delete-uninstall-entry".to_owned());
            if self.fail_delete_uninstall {
                return Err("simulated uninstall key deletion failure".to_owned());
            }
            self.uninstall_entry = None;
            Ok(())
        }

        fn run_elevated_msi(&mut self, msi_path: &Path, quiet: bool) -> Result<MsiOutcome, String> {
            self.events.push("msi".to_owned());
            let bytes = fs::read(msi_path).unwrap_or_default();
            self.msi_launches.push((msi_path.to_path_buf(), bytes));
            self.msi_quiet.push(quiet);
            self.msi_outcomes
                .pop_front()
                .unwrap_or(Ok(MsiOutcome::Succeeded))
        }

        fn launch_helper(&mut self, helper: &Path, working_dir: &Path) -> Result<(), String> {
            self.events.push("launch".to_owned());
            if self.launch_error {
                return Err("simulated helper launch failure".to_owned());
            }
            self.helper_launches
                .push((helper.to_path_buf(), working_dir.to_path_buf()));
            Ok(())
        }

        fn schedule_self_delete(&mut self, exe: &Path) -> Result<(), String> {
            self.events
                .push(format!("schedule-self-delete:{}", exe.display()));
            if self.schedule_error {
                return Err("simulated self-delete scheduling failure".to_owned());
            }
            self.self_delete_calls.push(exe.to_path_buf());
            Ok(())
        }
    }

    fn info(message: &str) -> (NoticeKind, String) {
        (NoticeKind::Information, message.to_owned())
    }

    fn error(message: &str) -> (NoticeKind, String) {
        (NoticeKind::Error, message.to_owned())
    }

    #[test]
    fn default_install_skips_lockdown_browser_and_stages_registers_launches_in_order() {
        let mut host = FakeHost::new("normal-install");

        assert!(run_install(false, &mut host));

        let root = host.installed_root();
        let app = host.installed_app();
        let data = host.installed_data();
        let helper = host.installed_helper();
        let loader = host.installed_loader();
        assert!(root.is_dir() && app.is_dir() && data.is_dir());
        assert_eq!(fs::read(&helper).expect("read helper"), b"helper-payload");
        assert_eq!(fs::read(&loader).expect("read loader"), b"loader-payload");
        assert_eq!(host.attempts(shared::RESOURCE_ID_HELPER), 1);
        assert_eq!(host.attempts(shared::RESOURCE_ID_WEBVIEW2_LOADER), 1);
        assert_eq!(host.attempts(shared::RESOURCE_ID_LDB_MSI), 0);
        assert!(host.sleeps.is_empty());

        let temp_msi = shared::temp_msi_path(&host.temp_dir);
        assert!(host.msi_launches.is_empty());
        assert!(host.msi_quiet.is_empty());
        assert!(!temp_msi.exists());

        let desktop = host.desktop_shortcut();
        let start_menu = host.start_menu_shortcut();
        let expected_record = ShortcutRecord {
            target: helper.clone(),
            working_dir: app.clone(),
            description: shared::PRODUCT_NAME.to_owned(),
        };
        assert_eq!(host.shortcuts.get(&desktop), Some(&expected_record));
        assert_eq!(host.shortcuts.get(&start_menu), Some(&expected_record));
        assert_eq!(host.run_entry.as_ref(), Some(&helper));
        assert_eq!(host.uninstall_entry.as_ref(), Some(&helper));
        assert_eq!(host.helper_launches, vec![(helper, app)]);
        assert_eq!(host.self_delete_calls, Vec::<PathBuf>::new());
        assert_eq!(host.notices, vec![info(shared::MSG_INSTALL_SUCCESS)]);
        assert_eq!(
            host.events,
            [
                "stop",
                "write:101",
                "write:102",
                "shortcut",
                "shortcut",
                "run-entry",
                "uninstall-entry",
                "launch",
            ]
        );
    }

    #[test]
    fn enabled_lockdown_browser_install_stages_msi_registers_and_launches_in_order() {
        let mut host = FakeHost::new("enabled-install");

        assert!(run_install_with_ldb(false, &mut host, true));

        let root = host.installed_root();
        let app = host.installed_app();
        let data = host.installed_data();
        let helper = host.installed_helper();
        let loader = host.installed_loader();
        assert!(root.is_dir() && app.is_dir() && data.is_dir());
        assert_eq!(fs::read(&helper).expect("read helper"), b"helper-payload");
        assert_eq!(fs::read(&loader).expect("read loader"), b"loader-payload");
        assert_eq!(host.attempts(shared::RESOURCE_ID_HELPER), 1);
        assert_eq!(host.attempts(shared::RESOURCE_ID_WEBVIEW2_LOADER), 1);
        assert_eq!(host.attempts(shared::RESOURCE_ID_LDB_MSI), 1);
        assert!(host.sleeps.is_empty());

        let temp_msi = shared::temp_msi_path(&host.temp_dir);
        assert_eq!(
            host.msi_launches,
            vec![(temp_msi.clone(), b"msi-payload".to_vec())]
        );
        assert_eq!(host.msi_quiet, vec![false]);
        assert!(!temp_msi.exists(), "temporary MSI must be cleaned up");

        let desktop = host.desktop_shortcut();
        let start_menu = host.start_menu_shortcut();
        let expected_record = ShortcutRecord {
            target: helper.clone(),
            working_dir: app.clone(),
            description: shared::PRODUCT_NAME.to_owned(),
        };
        assert_eq!(host.shortcuts.get(&desktop), Some(&expected_record));
        assert_eq!(host.shortcuts.get(&start_menu), Some(&expected_record));
        assert_eq!(host.run_entry.as_ref(), Some(&helper));
        assert_eq!(host.uninstall_entry.as_ref(), Some(&helper));
        assert_eq!(host.helper_launches, vec![(helper, app)]);
        assert_eq!(host.self_delete_calls, Vec::<PathBuf>::new());
        assert_eq!(
            host.notices,
            vec![
                info(shared::MSG_LDB_INSTALLING),
                info(shared::MSG_INSTALL_SUCCESS),
            ]
        );
        assert_eq!(
            host.events,
            [
                "stop",
                "write:101",
                "write:102",
                "write:103",
                "msi",
                "shortcut",
                "shortcut",
                "run-entry",
                "uninstall-entry",
                "launch",
            ]
        );
    }

    #[test]
    fn quiet_install_suppresses_every_dialog() {
        let mut host = FakeHost::new("quiet-install");

        assert!(run_install(true, &mut host));

        assert!(host.notices.is_empty());
        assert!(host.msi_launches.is_empty());
        assert!(host.installed_helper().is_file());
        assert!(host.installed_loader().is_file());
        assert_eq!(host.shortcuts.len(), 2);
        assert_eq!(host.helper_launches.len(), 1);
        assert_eq!(host.run_entry.as_ref(), Some(&host.installed_helper()));

        let mut enabled_host = FakeHost::new("quiet-enabled-install");
        assert!(run_install_with_ldb(true, &mut enabled_host, true));
        assert!(enabled_host.notices.is_empty());
        assert_eq!(enabled_host.msi_launches.len(), 1);
        assert_eq!(enabled_host.msi_quiet, vec![true]);
    }

    #[test]
    fn existing_install_directories_are_tolerated_without_losing_data() {
        let mut host = FakeHost::new("existing-directories");
        host.add_lockdown_browser_marker();
        let root = host.installed_root();
        let app = host.installed_app();
        let data = host.installed_data();
        fs::create_dir_all(&root).expect("pre-create root");
        fs::create_dir_all(&data).expect("pre-create data");
        fs::write(data.join("existing-state"), b"keep").expect("seed existing state");
        fs::create_dir_all(&app).expect("pre-create app");
        fs::write(app.join("stale-file"), b"stale").expect("seed stale app file");

        assert!(run_install(false, &mut host));

        assert_eq!(
            fs::read(data.join("existing-state")).expect("read existing state"),
            b"keep"
        );
        assert_eq!(
            fs::read(host.installed_helper()).expect("read helper"),
            b"helper-payload"
        );
        assert_eq!(
            fs::read(host.installed_loader()).expect("read loader"),
            b"loader-payload"
        );
        assert_eq!(host.notices, vec![info(shared::MSG_INSTALL_SUCCESS)]);
    }

    #[test]
    fn existing_lockdown_browser_skips_msi_even_when_the_msi_slot_is_absent() {
        let mut host = FakeHost::new("ldb-present");
        host.add_lockdown_browser_marker();
        host.resources.remove(&shared::RESOURCE_ID_LDB_MSI);

        assert!(run_install_with_ldb(false, &mut host, true));

        assert!(host.msi_launches.is_empty());
        assert!(!host.events_contain("msi"));
        assert_eq!(host.notices, vec![info(shared::MSG_INSTALL_SUCCESS)]);
        assert_eq!(host.attempts(shared::RESOURCE_ID_LDB_MSI), 0);
        assert_eq!(host.helper_launches.len(), 1);
        assert_eq!(host.shortcuts.len(), 2);
        assert_eq!(host.run_entry.as_ref(), Some(&host.installed_helper()));
        assert!(!shared::temp_msi_path(&host.temp_dir).exists());
    }

    #[test]
    fn install_folder_and_localappdata_failures_are_reported_before_staging() {
        let mut missing_local = FakeHost::new("missing-localappdata");
        missing_local.local_app_data = None;
        assert!(!run_install(false, &mut missing_local));
        assert_eq!(
            missing_local.notices,
            vec![error(shared::MSG_LOCALAPPDATA_UNAVAILABLE)]
        );
        assert!(missing_local.events.is_empty());

        let mut blocked_root = FakeHost::new("blocked-root");
        fs::write(
            blocked_root.installed_root(),
            b"file blocks directory creation",
        )
        .expect("place blocking file");
        assert!(!run_install(false, &mut blocked_root));
        assert_eq!(
            blocked_root.notices,
            vec![error(shared::MSG_INSTALL_FOLDER_FAILED)]
        );
        assert!(blocked_root.events.is_empty());
    }

    #[test]
    fn staging_retries_up_to_ten_attempts_with_200ms_delays() {
        let mut succeeding = FakeHost::new("retry-then-succeed");
        succeeding
            .write_failures_remaining
            .insert(shared::RESOURCE_ID_HELPER, 9);

        assert!(run_install_with_ldb(true, &mut succeeding, true));

        assert_eq!(succeeding.attempts(shared::RESOURCE_ID_HELPER), 10);
        assert_eq!(succeeding.sleeps.len(), 9);
        assert!(
            succeeding
                .sleeps
                .iter()
                .all(|delay| *delay == Duration::from_millis(200))
        );
        assert_eq!(
            fs::read(succeeding.installed_helper()).expect("read helper"),
            b"helper-payload"
        );
        assert_eq!(succeeding.helper_launches.len(), 1);

        let mut failing = FakeHost::new("retry-exhausted");
        failing
            .write_failures_remaining
            .insert(shared::RESOURCE_ID_HELPER, 10);

        assert!(!run_install_with_ldb(false, &mut failing, true));

        assert_eq!(failing.attempts(shared::RESOURCE_ID_HELPER), 10);
        assert_eq!(failing.sleeps.len(), 9);
        assert!(
            failing
                .sleeps
                .iter()
                .all(|delay| *delay == Duration::from_millis(200))
        );
        assert_eq!(failing.notices, vec![error(shared::MSG_STAGE_FILES_FAILED)]);
        assert!(!failing.installed_helper().exists());
        assert!(failing.msi_launches.is_empty());
        assert!(failing.shortcuts.is_empty());
        assert!(failing.run_entry.is_none());
        assert!(failing.uninstall_entry.is_none());
        assert!(failing.helper_launches.is_empty());
        assert_eq!(failing.attempts(shared::RESOURCE_ID_WEBVIEW2_LOADER), 0);
        assert_eq!(failing.attempts(shared::RESOURCE_ID_LDB_MSI), 0);
    }

    #[test]
    fn missing_msi_slot_is_skipped_and_install_continues() {
        let mut host = FakeHost::new("missing-msi");
        host.resources.remove(&shared::RESOURCE_ID_LDB_MSI);

        assert!(run_install(false, &mut host));

        assert_eq!(host.notices, vec![info(shared::MSG_INSTALL_SUCCESS)]);
        assert!(host.msi_launches.is_empty());
        assert_eq!(host.shortcuts.len(), 2);
        assert_eq!(host.run_entry.as_ref(), Some(&host.installed_helper()));
        assert_eq!(host.helper_launches.len(), 1);
        assert!(host.installed_helper().is_file());
        assert!(host.installed_loader().is_file());
        assert!(!shared::temp_msi_path(&host.temp_dir).exists());
        assert_eq!(host.stop_calls, 1);

        // Even with LockDown Browser enabled, a missing embedded MSI is skipped
        // rather than treated as a fatal setup error.
        let mut enabled_host = FakeHost::new("missing-msi-enabled");
        enabled_host.resources.remove(&shared::RESOURCE_ID_LDB_MSI);
        assert!(run_install_with_ldb(false, &mut enabled_host, true));
        assert_eq!(
            enabled_host.notices,
            vec![info(shared::MSG_INSTALL_SUCCESS)]
        );
        assert!(enabled_host.msi_launches.is_empty());
        assert_eq!(enabled_host.shortcuts.len(), 2);
        assert_eq!(enabled_host.helper_launches.len(), 1);
    }

    #[test]
    fn msi_failure_reports_exit_status_and_cleans_up_the_temp_file() {
        let mut host = FakeHost::new("msi-failure");
        host.msi_outcomes.push_back(Ok(MsiOutcome::Failed(1603)));

        assert!(!run_install_with_ldb(false, &mut host, true));

        let expected_error = format!(
            "{} (msiexec exit code 1603). {}",
            shared::MSG_LDB_MSI_FAILED_PREFIX,
            shared::MSG_LDB_MSI_FAILED_ADVICE
        );
        assert_eq!(
            host.notices,
            vec![info(shared::MSG_LDB_INSTALLING), error(&expected_error)]
        );
        let temp_msi = shared::temp_msi_path(&host.temp_dir);
        assert_eq!(
            host.msi_launches,
            vec![(temp_msi.clone(), b"msi-payload".to_vec())]
        );
        assert!(!temp_msi.exists());
        assert!(host.shortcuts.is_empty());
        assert!(host.run_entry.is_none());
        assert!(host.uninstall_entry.is_none());
        assert!(host.helper_launches.is_empty());
        assert!(!host.events_contain("shortcut"));
        assert!(!host.events_contain("launch"));

        let mut quiet_host = FakeHost::new("msi-failure-quiet");
        quiet_host
            .msi_outcomes
            .push_back(Ok(MsiOutcome::Failed(1602)));
        assert!(!run_install_with_ldb(true, &mut quiet_host, true));
        assert!(quiet_host.notices.is_empty());
        assert!(!shared::temp_msi_path(&quiet_host.temp_dir).exists());
        assert!(quiet_host.shortcuts.is_empty());
    }

    #[test]
    fn msi_timeout_and_launch_errors_are_reported_and_cleaned_up() {
        let mut timed_out = FakeHost::new("msi-timeout");
        timed_out.msi_outcomes.push_back(Ok(MsiOutcome::TimedOut));

        assert!(!run_install_with_ldb(false, &mut timed_out, true));

        assert_eq!(
            timed_out.notices,
            vec![
                info(shared::MSG_LDB_INSTALLING),
                error(shared::MSG_LDB_MSI_TIMED_OUT)
            ]
        );
        assert!(!shared::temp_msi_path(&timed_out.temp_dir).exists());
        assert!(timed_out.shortcuts.is_empty());
        assert!(timed_out.helper_launches.is_empty());

        let mut launch_failed = FakeHost::new("msi-launch-failed");
        launch_failed.msi_outcomes.push_back(Err(
            "The operation was canceled by the user (Windows error 1223).".to_owned(),
        ));

        assert!(!run_install_with_ldb(false, &mut launch_failed, true));

        let expected_error = format!(
            "{} The operation was canceled by the user (Windows error 1223). {}",
            shared::MSG_LDB_MSI_LAUNCH_FAILED,
            shared::MSG_LDB_MSI_FAILED_ADVICE
        );
        assert_eq!(
            launch_failed.notices,
            vec![info(shared::MSG_LDB_INSTALLING), error(&expected_error)]
        );
        assert!(!shared::temp_msi_path(&launch_failed.temp_dir).exists());
        assert!(launch_failed.shortcuts.is_empty());
        assert!(launch_failed.helper_launches.is_empty());
    }

    #[test]
    fn shortcut_and_registration_failures_stop_before_launching() {
        let mut shortcut_failed = FakeHost::new("shortcut-failure");
        shortcut_failed.add_lockdown_browser_marker();
        shortcut_failed.shortcut_error = true;

        assert!(!run_install(false, &mut shortcut_failed));
        assert_eq!(
            shortcut_failed.notices,
            vec![error(shared::MSG_SHORTCUT_FAILED)]
        );
        assert!(shortcut_failed.run_entry.is_none());
        assert!(shortcut_failed.helper_launches.is_empty());

        let mut registration_failed = FakeHost::new("registration-failure");
        registration_failed.add_lockdown_browser_marker();
        registration_failed.registration_error = true;

        assert!(!run_install(false, &mut registration_failed));
        assert_eq!(
            registration_failed.notices,
            vec![error(shared::MSG_REGISTRATION_FAILED)]
        );
        assert_eq!(registration_failed.shortcuts.len(), 2);
        assert!(registration_failed.run_entry.is_none());
        assert!(registration_failed.uninstall_entry.is_none());
        assert!(registration_failed.helper_launches.is_empty());
    }

    #[test]
    fn uninstall_removes_shortcuts_registry_app_data_and_empty_directories() {
        let mut host = FakeHost::new("uninstall");
        host.add_lockdown_browser_marker();
        assert!(run_install(true, &mut host));
        host.seed_data_and_legacy_shortcut();
        let ldb_marker = host.lockdown_paths[0].clone();
        let root = host.installed_root();
        assert!(host.desktop_shortcut().exists());
        assert!(host.start_menu_shortcut().exists());
        assert!(host.legacy_shortcut.exists());

        assert!(shared::run_uninstall(false, &mut host));

        assert_eq!(host.notices, vec![info(shared::MSG_UNINSTALL_SUCCESS)]);
        assert!(host.run_entry.is_none());
        assert!(host.uninstall_entry.is_none());
        assert!(!host.desktop_shortcut().exists());
        assert!(!host.start_menu_shortcut().exists());
        assert!(!host.legacy_shortcut.exists());
        assert!(!host.installed_helper().exists());
        assert!(!host.installed_loader().exists());
        assert!(!host.installed_data().exists());
        assert!(!host.installed_app().exists());
        assert!(!root.exists());
        assert!(host.self_delete_calls.is_empty());
        assert!(
            host.helper_launches.len() == 1,
            "only install launched helper"
        );
        assert!(
            ldb_marker.exists(),
            "uninstall must not remove LockDown Browser"
        );
        assert_eq!(host.stop_calls, 2);
    }

    #[test]
    fn quiet_uninstall_of_a_missing_install_is_idempotent_and_silent() {
        let mut host = FakeHost::new("uninstall-empty");

        assert!(shared::run_uninstall(true, &mut host));

        assert!(host.notices.is_empty());
        assert!(host.self_delete_calls.is_empty());
        assert_eq!(host.stop_calls, 1);
    }

    #[test]
    fn helper_self_uninstall_skips_its_running_executable_and_schedules_deletion() {
        let mut host = FakeHost::new("self-uninstall");
        host.add_lockdown_browser_marker();
        assert!(run_install(true, &mut host));
        host.seed_data_and_legacy_shortcut();
        let helper = host.installed_helper();
        host.current_exe = helper.clone();
        let app = host.installed_app();
        let root = host.installed_root();

        assert!(shared::run_uninstall(false, &mut host));

        assert_eq!(host.notices, vec![info(shared::MSG_UNINSTALL_SUCCESS)]);
        assert_eq!(host.self_delete_calls, vec![helper.clone()]);
        assert!(
            helper.exists(),
            "running executable is left for deferred deletion"
        );
        assert!(!host.installed_loader().exists());
        assert!(!host.installed_data().exists());
        assert!(app.exists(), "app stays until the executable is deleted");
        assert!(root.exists(), "root stays while app is non-empty");
        assert!(host.run_entry.is_none());
        assert!(host.uninstall_entry.is_none());
        assert!(!host.desktop_shortcut().exists());
        assert!(!host.start_menu_shortcut().exists());
        assert!(!host.legacy_shortcut.exists());
        assert!(
            host.events
                .iter()
                .any(|event| event.starts_with("schedule-self-delete:"))
        );
    }

    #[test]
    fn uninstall_failures_show_the_error_unless_quiet() {
        let mut non_quiet = FakeHost::new("uninstall-failure");
        non_quiet.fail_delete_run = true;

        assert!(!shared::run_uninstall(false, &mut non_quiet));
        assert_eq!(non_quiet.notices, vec![error(shared::MSG_UNINSTALL_FAILED)]);

        let mut quiet = FakeHost::new("uninstall-failure-quiet");
        quiet.fail_delete_uninstall = true;

        assert!(!shared::run_uninstall(true, &mut quiet));
        assert!(quiet.notices.is_empty());
    }

    #[test]
    fn failed_deferred_self_delete_marks_uninstall_failed() {
        let mut host = FakeHost::new("self-delete-failure");
        host.add_lockdown_browser_marker();
        assert!(run_install(true, &mut host));
        let helper = host.installed_helper();
        host.current_exe = helper.clone();
        host.schedule_error = true;

        assert!(!shared::run_uninstall(false, &mut host));
        assert_eq!(host.notices, vec![error(shared::MSG_UNINSTALL_FAILED)]);
        assert!(host.self_delete_calls.is_empty());
    }

    #[test]
    fn setup_command_line_dispatches_default_install_and_quiet_uninstall() {
        let mut host = FakeHost::new("setup-argument-dispatch");
        host.add_lockdown_browser_marker();

        assert!(run_with_host(&[], &mut host));
        assert_eq!(host.notices, vec![info(shared::MSG_INSTALL_SUCCESS)]);
        assert_eq!(host.helper_launches.len(), 1);
        assert_eq!(host.shortcuts.len(), 2);

        let args = [OsString::from("/quiet"), OsString::from("--UNINSTALL")];
        assert!(run_with_host(&args, &mut host));
        assert_eq!(
            host.notices,
            vec![info(shared::MSG_INSTALL_SUCCESS)],
            "quiet uninstall must not show a second dialog"
        );
        assert_eq!(host.helper_launches.len(), 1);
        assert_eq!(host.stop_calls, 2);
        assert!(host.shortcuts.is_empty());
        assert!(host.run_entry.is_none());
        assert!(host.uninstall_entry.is_none());
        assert!(!host.installed_root().exists());
        assert!(host.self_delete_calls.is_empty());
    }

    #[test]
    fn missing_mandatory_helper_slot_reports_the_payload_error() {
        let mut host = FakeHost::new("missing-helper");
        host.resources.remove(&shared::RESOURCE_ID_HELPER);

        assert!(!run_install(false, &mut host));

        assert_eq!(
            host.notices,
            vec![error(shared::MSG_HELPER_PAYLOAD_MISSING)]
        );
        assert!(host.installed_root().is_dir());
        assert!(host.installed_app().is_dir());
        assert!(host.installed_data().is_dir());
        assert!(!host.installed_helper().exists());
        assert!(!host.installed_loader().exists());
        assert_eq!(host.stop_calls, 1);
        assert_eq!(host.attempts(shared::RESOURCE_ID_HELPER), 0);
        assert_eq!(host.attempts(shared::RESOURCE_ID_WEBVIEW2_LOADER), 0);
        assert_eq!(host.attempts(shared::RESOURCE_ID_LDB_MSI), 0);
        assert!(host.msi_launches.is_empty());
        assert!(host.shortcuts.is_empty());
        assert!(host.helper_launches.is_empty());
    }

    #[test]
    fn missing_optional_loader_slot_is_skipped_on_a_fresh_install() {
        let mut host = FakeHost::new("missing-loader");
        host.add_lockdown_browser_marker();
        host.resources.remove(&shared::RESOURCE_ID_WEBVIEW2_LOADER);

        assert!(run_install(false, &mut host));

        assert!(host.installed_helper().is_file());
        assert!(!host.installed_loader().exists());
        assert_eq!(host.attempts(shared::RESOURCE_ID_HELPER), 1);
        assert_eq!(host.attempts(shared::RESOURCE_ID_WEBVIEW2_LOADER), 0);
        assert_eq!(host.notices, vec![info(shared::MSG_INSTALL_SUCCESS)]);
        assert_eq!(host.shortcuts.len(), 2);
        assert_eq!(host.helper_launches.len(), 1);
    }

    #[test]
    fn loader_staging_failure_aborts_before_ldb_shortcuts_or_registration() {
        let mut host = FakeHost::new("loader-staging-failure");
        host.write_failures_remaining
            .insert(shared::RESOURCE_ID_WEBVIEW2_LOADER, 10);

        assert!(!run_install(false, &mut host));

        assert_eq!(host.notices, vec![error(shared::MSG_STAGE_FILES_FAILED)]);
        assert_eq!(host.attempts(shared::RESOURCE_ID_HELPER), 1);
        assert_eq!(host.attempts(shared::RESOURCE_ID_WEBVIEW2_LOADER), 10);
        assert_eq!(host.attempts(shared::RESOURCE_ID_LDB_MSI), 0);
        assert_eq!(host.sleeps.len(), 9);
        assert!(host.msi_launches.is_empty());
        assert!(host.shortcuts.is_empty());
        assert!(host.run_entry.is_none());
        assert!(host.uninstall_entry.is_none());
        assert!(host.helper_launches.is_empty());
    }

    #[test]
    fn msi_staging_failure_retries_cleans_up_and_stops_before_notice_or_registration() {
        let mut host = FakeHost::new("msi-staging-failure");
        host.write_failures_remaining
            .insert(shared::RESOURCE_ID_LDB_MSI, 10);

        assert!(!run_install_with_ldb(false, &mut host, true));

        assert_eq!(host.notices, vec![error(shared::MSG_LDB_MSI_STAGE_FAILED)]);
        assert_eq!(host.attempts(shared::RESOURCE_ID_HELPER), 1);
        assert_eq!(host.attempts(shared::RESOURCE_ID_WEBVIEW2_LOADER), 1);
        assert_eq!(host.attempts(shared::RESOURCE_ID_LDB_MSI), 10);
        assert_eq!(host.sleeps.len(), 9);
        assert!(
            host.sleeps
                .iter()
                .all(|delay| *delay == Duration::from_millis(200))
        );
        let temp_msi = shared::temp_msi_path(&host.temp_dir);
        assert!(!temp_msi.exists());
        assert!(host.msi_launches.is_empty());
        assert!(!host.events_contain("msi"));
        assert!(host.shortcuts.is_empty());
        assert!(host.run_entry.is_none());
        assert!(host.uninstall_entry.is_none());
        assert!(host.helper_launches.is_empty());
        assert!(
            !host
                .notices
                .iter()
                .any(|(_, message)| message == shared::MSG_LDB_INSTALLING)
        );
    }
}
