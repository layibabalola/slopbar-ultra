//! Windows UI Automation. Only the single foreground provider window may receive
//! an Invoke. No keystrokes, coordinates, web browser automation or global hooks.
use super::{Flow, Outcome, Provider, Step, Target};
use std::time::{Duration, Instant};
use windows::core::Interface;
use windows::Win32::System::{Com::*, Variant::VARIANT};
use windows::Win32::UI::Accessibility::*;
use windows_sys::Win32::{
    Foundation::{CloseHandle, HWND, LPARAM},
    System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION},
    UI::WindowsAndMessaging::*,
};

fn trusted(provider: Provider, path: &str) -> bool {
    let path = path.to_ascii_lowercase();
    let local = std::env::var("LOCALAPPDATA").unwrap_or_default().to_ascii_lowercase();
    let programs = std::env::var("ProgramFiles").unwrap_or_default().to_ascii_lowercase();
    if local.is_empty() || programs.is_empty() { return false; }
    let package = path.strip_prefix(&format!(r"{programs}\windowsapps\")).unwrap_or_default();
    match provider {
        Provider::Claude => (package.starts_with("claude_") && package.contains(r"_pzs8sxrjxfjjc\")
            && package.ends_with(r"\claude.exe")) || path == format!(r"{local}\anthropicclaude\claude.exe"),
        Provider::Codex => package.starts_with("openai.codex_")
            && (package.ends_with(r"_2p2nqsd0c76g0\app\chatgpt.exe") || package.ends_with(r"_2p2nqsd0c76g0\app\codex.exe")),
        Provider::Gemini => path == format!(r"{local}\programs\antigravity\antigravity.exe")
            || path == format!(r"{programs}\antigravity\antigravity.exe"),
    }
}

fn belongs(hwnd: HWND, provider: Provider) -> bool {
    // SAFETY: Windows fills the supplied PID and bounded UTF-16 path buffer.
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() { return false; }
        let mut path = [0u16; 1024];
        let mut size = path.len() as u32;
        let ok = QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut size);
        CloseHandle(process);
        ok != 0 && trusted(provider, &String::from_utf16_lossy(&path[..size as usize]))
    }
}

fn windows_for(provider: Provider) -> Vec<HWND> {
    unsafe extern "system" fn window(hwnd: HWND, data: LPARAM) -> i32 {
        let (provider, found) = &mut *(data as *mut (Provider, Vec<HWND>));
        if IsWindowVisible(hwnd) != 0 && GetWindow(hwnd, GW_OWNER).is_null() && belongs(hwnd, *provider) {
            found.push(hwnd);
        }
        1
    }
    let mut data = (provider, Vec::<HWND>::new());
    // SAFETY: EnumWindows is synchronous, the callback borrows this stack frame.
    unsafe { EnumWindows(Some(window), &mut data as *mut _ as LPARAM); }
    data.1
}

fn launch(provider: Provider) -> bool {
    use std::os::windows::process::CommandExt;
    use crate::desktop_apps as apps;
    match provider {
        Provider::Claude if apps::claude_configs().iter().any(|p| p.is_file()) => apps::open_claude().is_ok(),
        Provider::Gemini if apps::antigravity_configs().iter().any(|p| p.is_file())
            || std::env::var_os("LOCALAPPDATA").is_some_and(|p| std::path::PathBuf::from(p)
                .join(r"Programs\Antigravity\Antigravity.exe").is_file()) => apps::open_gemini().is_ok(),
        Provider::Codex if apps::codex_installed() => std::process::Command::new("explorer.exe")
            .arg(r"shell:AppsFolder\OpenAI.Codex_2p2nqsd0c76g0!App")
            .creation_flags(0x08000000).spawn().is_ok(),
        _ => false,
    }
}

fn unlocked() -> bool {
    crate::desktop::of_process().is_some_and(|d| d.problem().is_none() && d.locked == Some(false))
}

struct Com;
impl Drop for Com {
    fn drop(&mut self) { unsafe { CoUninitialize() } }
}

/// Passive readback only while this app is in front. Never reopens the menu.
pub(super) fn confirmed(target: &Target) -> bool {
    unsafe {
        let hwnd = GetForegroundWindow();
        if !belongs(hwnd, target.provider) || !unlocked() || CoInitializeEx(None, COINIT_MULTITHREADED).is_err() {
            return false;
        }
        let _com = Com;
        let Ok(uia) = CoCreateInstance::<_, IUIAutomation>(&CUIAutomation8, None, CLSCTX_INPROC_SERVER) else { return false };
        let Ok(root) = uia.ElementFromHandle(windows::Win32::Foundation::HWND(hwnd)) else { return false };
        matches!(candidate(&uia, &root, &Flow::default(), target), Some((_, Step::Current, _)))
    }
}

pub(super) fn drive(target: &Target, current: &dyn Fn() -> bool) -> Outcome {
    // SAFETY: COM is initialized and released on this worker. No interface crosses threads.
    unsafe {
        if !unlocked() || CoInitializeEx(None, COINIT_MULTITHREADED).is_err() { return Outcome::Manual; }
        let _com = Com;
        attempt(target, current).unwrap_or(Outcome::Manual)
    }
}

unsafe fn attempt(target: &Target, current: &dyn Fn() -> bool) -> Option<Outcome> {
    let automation: IUIAutomation = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).ok()?;
    let config = automation.cast::<IUIAutomation2>().ok()?;
    config.SetConnectionTimeout(1200).ok()?;
    config.SetTransactionTimeout(1200).ok()?;
    let start = Instant::now();
    let mut launched = false;
    let provider = target.provider;
    let hwnd = loop {
        if !current() || start.elapsed() > Duration::from_secs(10) { return None; }
        match windows_for(provider).as_slice() {
            [only] => break *only,
            [] if !launched => {
                if !launch(provider) { return None; }
                launched = true;
            }
            [] => {}
            _ => return None,
        }
        std::thread::sleep(Duration::from_millis(250));
    };
    if !current() || !unlocked() { return None; }
    if IsIconic(hwnd) != 0 { ShowWindowAsync(hwnd, SW_RESTORE); }
    SetForegroundWindow(hwnd);
    let mut flow = Flow::default();
    for _ in 0..16 {
        std::thread::sleep(Duration::from_millis(350));
        if !current() || !unlocked() || !belongs(hwnd, provider) || GetForegroundWindow() != hwnd { return None; }
        let root = automation.ElementFromHandle(windows::Win32::Foundation::HWND(hwnd)).ok()?;
        let Some((element, step, label)) = candidate(&automation, &root, &flow, target) else { continue };
        if step == Step::Current { return Some(Outcome::Verified); }
        if step == Step::Logout {
            let message = format!("Sign out of {} to switch to {}?\n\nSave your work first. You may need to sign in again.\0",
                crate::desktop_apps::app_name(provider), target.email);
            let wide: Vec<_> = message.encode_utf16().collect();
            if MessageBoxW(hwnd, wide.as_ptr(), windows_sys::w!("SlopBar"), MB_YESNO | MB_DEFBUTTON2 | MB_ICONQUESTION) != IDYES {
                return None;
            }
        }
        let invoke = element.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId).ok()?;
        if !current() || !unlocked() || GetForegroundWindow() != hwnd || !belongs(hwnd, provider)
            || element.CurrentName().ok()?.to_string() != label || !element.CurrentIsEnabled().ok()?.as_bool()
            || element.CurrentIsOffscreen().ok()?.as_bool() { return None; }
        invoke.Invoke().ok()?;
        match step {
            Step::Profile => flow.profile = true,
            Step::Switch => flow.switch = true,
            Step::Logout => flow.logout = true,
            Step::Select | Step::Login => return Some(Outcome::Waiting),
            Step::Current => unreachable!(),
        }
    }
    None
}

unsafe fn candidate(uia: &IUIAutomation, root: &IUIAutomationElement, flow: &Flow, target: &Target)
    -> Option<(IUIAutomationElement, Step, String)> {
    let role = |id: UIA_CONTROLTYPE_ID| uia.CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(id.0));
    let buttons = uia.CreateOrCondition(&role(UIA_ButtonControlTypeId).ok()?, &role(UIA_MenuItemControlTypeId).ok()?).ok()?;
    let filter = uia.CreateOrCondition(&buttons, &role(UIA_ListItemControlTypeId).ok()?).ok()?;
    let cache = uia.CreateCacheRequest().ok()?;
    for key in [UIA_NamePropertyId, UIA_IsOffscreenPropertyId, UIA_ControlTypePropertyId, UIA_IsEnabledPropertyId] {
        cache.AddProperty(key).ok()?;
    }
    let controls = root.FindAllBuildCache(TreeScope_Descendants, &filter, &cache).ok()?;
    let count = controls.Length().ok()?;
    if count > 512 { return None; }
    let mut items = vec![];
    let mut elements = vec![];
    for index in 0..count {
        let e = controls.GetElement(index).ok()?;
        if e.CachedIsOffscreen().ok()?.as_bool() || !e.CachedIsEnabled().ok()?.as_bool() { continue; }
        let name = e.CachedName().ok()?.to_string();
        let menu = e.CachedControlType().ok()? == UIA_MenuItemControlTypeId;
        let selected = name.eq_ignore_ascii_case(&target.email) &&
            e.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)
            .and_then(|item| item.CurrentIsSelected()).is_ok_and(|b| b.as_bool());
        if let Some(step) = flow.classify(&name, menu, selected, target) {
            items.push(step);
            elements.push((e, name));
        }
    }
    let (i, step) = flow.next(&items)?;
    let (e, name) = elements.swap_remove(i);
    Some((e, step, name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_windows_must_match_installed_application_paths() {
        let programs = std::env::var("ProgramFiles").unwrap();
        let local = std::env::var("LOCALAPPDATA").unwrap();
        assert!(trusted(Provider::Claude, &format!(r"{programs}\WindowsApps\Claude_1_x64__pzs8sxrjxfjjc\app\Claude.exe")));
        assert!(trusted(Provider::Codex, &format!(r"{programs}\WindowsApps\OpenAI.Codex_1_x64__2p2nqsd0c76g0\app\ChatGPT.exe")));
        assert!(trusted(Provider::Gemini, &format!(r"{local}\Programs\Antigravity\Antigravity.exe")));
        for provider in Provider::ALL {
            assert!(!trusted(provider, r"C:\Temp\ChatGPT.exe"));
            assert!(!trusted(provider, &format!(r"{programs}\Google\Chrome\Application\chrome.exe")));
        }
    }

    /// Run explicitly in an isolated Windows test session. The only window
    /// touched is created here and contains a synthetic account picker.
    #[test]
    #[ignore = "creates a disposable native test window"]
    fn synthetic_windows_account_picker() {
        use std::ptr::null_mut;
        use windows_sys::w;
        // SAFETY: the thread owns all HWNDs. All labels are static UTF-16 strings.
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
            let _com = Com;
            let uia: IUIAutomation = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).unwrap();
            let parent = CreateWindowExW(WS_EX_TOOLWINDOW, w!("STATIC"), w!("SlopBar fixture"),
                WS_POPUP | WS_VISIBLE, 0, 0, 320, 150, null_mut(), null_mut(), null_mut(), std::ptr::null());
            assert!(!parent.is_null());
            let add = |y| CreateWindowExW(0, w!("BUTTON"), w!("new@example.invalid"),
                WS_CHILD | WS_VISIBLE, 10, y, 240, 32, parent, null_mut(), null_mut(), std::ptr::null());
            assert!(!add(10).is_null());
            let root = uia.ElementFromHandle(windows::Win32::Foundation::HWND(parent)).unwrap();
            let flow = Flow { profile: true, switch: true, logout: false };
            for provider in Provider::ALL {
                let mut target = Target { provider, email: "other@example.invalid".into(), id: "test".into() };
                assert!(candidate(&uia, &root, &flow, &target).is_none());
                target.email = "new@example.invalid".into();
                let (button, step, _) = candidate(&uia, &root, &flow, &target).expect("one exact UIA match");
                assert_eq!(step, Step::Select);
                button.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId).unwrap().Invoke().unwrap();
                let second = add(60);
                assert!(!second.is_null());
                assert!(candidate(&uia, &root, &flow, &target).is_none());
                DestroyWindow(second);
            }
            DestroyWindow(parent);
        }
    }
}
