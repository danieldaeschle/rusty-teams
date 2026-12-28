//! Windows taskbar Jump List. Explorer calls run on one apartment, off the UI thread.
use std::collections::HashSet;
use std::sync::mpsc::{Sender, channel};
use std::thread::JoinHandle;

use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoUninitialize, StructuredStorage::PROPVARIANT,
};
use windows::Win32::UI::Shell::{
    Common::{IObjectArray, IObjectCollection},
    DestinationList, EnumerableObjectCollection, ICustomDestinationList, IShellLinkW,
    PropertiesSystem::{IPropertyStore, PSCoerceToCanonicalValue},
    ShellLink,
};
use windows::core::{GUID, HSTRING, Interface, PCWSTR, Result};

use super::{MEETING_FLAG, MeetingShortcut};

type Menu = (String, Vec<MeetingShortcut>);

pub struct JumpList {
    sender: Option<Sender<Menu>>,
    worker: Option<JoinHandle<()>>,
}

// Keep the default installation's existing taskbar group. Named accounts
// need separate groups or one process replaces the other's meetings.
pub fn meeting_app_id() -> String {
    store::account::process()
        .name()
        .map(|name| format!("RustyTeams.Account.{name}"))
        .unwrap_or_else(|| "RustyTeams.Desktop".into())
}

impl JumpList {
    pub fn new() -> Self {
        let (sender, receiver) = channel::<Menu>();
        let worker = std::thread::Builder::new()
            .name("meeting-jump-list".into())
            .spawn(move || {
                // All COM objects are created and dropped within this apartment.
                unsafe {
                    if CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_err() {
                        return;
                    }
                    if let Ok(list) = CoCreateInstance::<_, ICustomDestinationList>(
                        &DestinationList,
                        None,
                        CLSCTX_INPROC_SERVER,
                    ) {
                        let id = HSTRING::from(meeting_app_id());
                        let app_id = PCWSTR(id.as_ptr());
                        if list.SetAppID(app_id).is_err() {
                            drop(list);
                            CoUninitialize();
                            return;
                        }
                        // Explorer forgets removals after CommitList. Keep
                        // them until the process-specific keys expire.
                        let mut hidden = HashSet::new();
                        while let Ok(menu) = receiver.recv() {
                            let menu = receiver.try_iter().last().unwrap_or(menu);
                            if menu.1.is_empty() {
                                let _ = list.DeleteList(app_id);
                                continue;
                            }
                            if let Err(error) = publish(&list, menu, &mut hidden) {
                                let _ = list.AbortList();
                                // Explorer can disable custom categories through its privacy settings.
                                log::debug!("Meeting Jump List unavailable: {:?}", error.code());
                            }
                        }
                        let _ = list.DeleteList(app_id);
                    }
                    CoUninitialize();
                }
            })
            .ok();
        Self {
            sender: Some(sender),
            worker,
        }
    }

    pub fn update(&self, menu: Menu) {
        if let Some(sender) = &self.sender {
            let _ = sender.send(menu);
        }
    }
}

impl Drop for JumpList {
    fn drop(&mut self) {
        self.sender.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

// System.Title (PKEY_Title) is the display label for an IShellLink destination.
const TITLE: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xf29f85e0_4ff9_1068_ab91_08002b27b3d9),
    pid: 2,
};

unsafe fn publish(
    list: &ICustomDestinationList,
    (heading, meetings): Menu,
    hidden: &mut HashSet<String>,
) -> Result<()> {
    unsafe {
        let mut slots = 0;
        let removed: IObjectArray = list.BeginList(&mut slots)?;
        for i in 0..removed.GetCount()? {
            if let Ok(link) = removed.GetAt::<IShellLinkW>(i) {
                let mut args = [0; 512];
                if link.GetArguments(&mut args).is_ok() {
                    let end = args.iter().position(|&c| c == 0).unwrap_or(args.len());
                    hidden.insert(String::from_utf16_lossy(&args[..end]));
                }
            }
        }
        let collection: IObjectCollection =
            CoCreateInstance(&EnumerableObjectCollection, None, CLSCTX_INPROC_SERVER)?;
        let exe = HSTRING::from(std::env::current_exe()?.as_os_str());
        for meeting in meetings.into_iter().take(slots as usize) {
            let mut args = store::account::process().arguments();
            args.extend([MEETING_FLAG.to_owned(), meeting.key.to_string()]);
            let args = args.join(" ");
            if hidden.contains(&args) {
                continue;
            }
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
            link.SetPath(&exe)?;
            link.SetArguments(&HSTRING::from(args))?;
            link.SetIconLocation(&exe, 0)?;
            let properties: IPropertyStore = link.cast()?;
            let mut title = PROPVARIANT::from(meeting.label.as_str());
            PSCoerceToCanonicalValue(&TITLE, &mut title)?;
            properties.SetValue(&TITLE, &title)?;
            properties.Commit()?;
            collection.AddObject(&link)?;
        }
        let items: IObjectArray = collection.cast()?;
        if items.GetCount()? > 0 {
            list.AppendCategory(&HSTRING::from(heading), &items)?;
        }
        list.CommitList()
    }
}
