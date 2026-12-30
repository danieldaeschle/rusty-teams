//! The Wi-Fi network this computer is connected to. Read only when it is needed: Windows shows
//! the user that the app asked for the location.

use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Network {
    pub name: String,
    /// The address of the access point as `aa:bb:cc:dd:ee:ff`.
    pub access_point: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reading {
    Connected(Network),
    NotConnected,
    /// The system does not let the app see the network.
    NotAllowed,
}

/// Whether [`read`] can work on this system.
pub const fn supported() -> bool {
    cfg!(any(windows, target_os = "linux"))
}

pub async fn read() -> Reading {
    #[cfg(windows)]
    return tokio::task::spawn_blocking(windows_wifi::read)
        .await
        .unwrap_or(Reading::NotConnected);
    #[cfg(target_os = "linux")]
    return linux_wifi::read().await.unwrap_or(Reading::NotConnected);
    #[cfg(not(any(windows, target_os = "linux")))]
    Reading::NotConnected
}

/// Gets a message each time the network may have changed, as long as the receiver lives.
pub fn changes() -> UnboundedReceiver<()> {
    let (sender, receiver) = unbounded_channel();
    #[cfg(windows)]
    windows_wifi::watch(sender);
    #[cfg(target_os = "linux")]
    tokio::spawn(linux_wifi::watch(sender));
    #[cfg(not(any(windows, target_os = "linux")))]
    drop(sender);
    receiver
}

#[cfg(any(windows, test))]
fn address_text(address: [u8; 6]) -> String {
    address
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<Vec<_>>()
        .join(":")
}

#[cfg(windows)]
mod windows_wifi {
    use std::ffi::c_void;
    use std::sync::{Mutex, Once};

    use tokio::sync::mpsc::UnboundedSender;
    use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, HANDLE};
    use windows::Win32::NetworkManagement::WiFi::{
        L2_NOTIFICATION_DATA, WLAN_CONNECTION_ATTRIBUTES, WLAN_INTERFACE_INFO_LIST,
        WLAN_NOTIFICATION_SOURCE_ACM, WlanCloseHandle, WlanEnumInterfaces, WlanFreeMemory,
        WlanOpenHandle, WlanQueryInterface, WlanRegisterNotification,
        wlan_intf_opcode_current_connection, wlan_notification_acm_connection_complete,
        wlan_notification_acm_disconnected,
    };

    use super::{Network, Reading, address_text};

    const CLIENT_VERSION: u32 = 2;

    static LISTENERS: Mutex<Vec<UnboundedSender<()>>> = Mutex::new(Vec::new());

    struct Client(HANDLE);

    impl Client {
        fn open() -> Option<Client> {
            let (mut version, mut handle) = (0, HANDLE::default());
            // SAFETY: both pointers are valid for the call.
            let result = unsafe { WlanOpenHandle(CLIENT_VERSION, None, &mut version, &mut handle) };
            (result == 0).then_some(Client(handle))
        }
    }

    impl Drop for Client {
        fn drop(&mut self) {
            // SAFETY: the handle came from `WlanOpenHandle` and is closed once.
            unsafe { WlanCloseHandle(self.0, None) };
        }
    }

    pub fn read() -> Reading {
        let Some(client) = Client::open() else {
            return Reading::NotConnected;
        };
        let mut list: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
        // SAFETY: the handle is open and `list` is valid for the call.
        if unsafe { WlanEnumInterfaces(client.0, None, &mut list) } != 0 || list.is_null() {
            return Reading::NotConnected;
        }
        // SAFETY: Windows filled `dwNumberOfItems` entries behind the list's head.
        let adapters = unsafe {
            std::slice::from_raw_parts(
                (&raw const (*list).InterfaceInfo)
                    .cast::<windows::Win32::NetworkManagement::WiFi::WLAN_INTERFACE_INFO>(),
                (*list).dwNumberOfItems as usize,
            )
        };
        let mut found = Reading::NotConnected;
        for adapter in adapters {
            let (mut size, mut data) = (0, std::ptr::null_mut::<c_void>());
            // SAFETY: the handle is open and the pointers are valid for the call.
            let result = unsafe {
                WlanQueryInterface(
                    client.0,
                    &adapter.InterfaceGuid,
                    wlan_intf_opcode_current_connection,
                    None,
                    &mut size,
                    &mut data,
                    None,
                )
            };
            if result == ERROR_ACCESS_DENIED.0 {
                found = Reading::NotAllowed;
            }
            if result != 0 || data.is_null() {
                continue;
            }
            if size as usize >= size_of::<WLAN_CONNECTION_ATTRIBUTES>() {
                // SAFETY: this opcode answers with the attributes, and the size was checked.
                let connection = unsafe { &*data.cast::<WLAN_CONNECTION_ATTRIBUTES>() };
                let association = connection.wlanAssociationAttributes;
                let length = (association.dot11Ssid.uSSIDLength as usize).min(32);
                if length > 0 {
                    found = Reading::Connected(Network {
                        name: String::from_utf8_lossy(&association.dot11Ssid.ucSSID[..length])
                            .into_owned(),
                        access_point: address_text(association.dot11Bssid),
                    });
                }
            }
            // SAFETY: Windows allocated the answer for the caller.
            unsafe { WlanFreeMemory(data) };
            if matches!(found, Reading::Connected(_)) {
                break;
            }
        }
        // SAFETY: Windows allocated the list for the caller; `adapters` is not used any more.
        unsafe { WlanFreeMemory(list.cast()) };
        found
    }

    unsafe extern "system" fn changed(data: *mut L2_NOTIFICATION_DATA, _: *mut c_void) {
        // SAFETY: Windows passes a valid notification for the time of the call.
        let Some(data) = (unsafe { data.as_ref() }) else {
            return;
        };
        let code = data.NotificationCode as i32;
        if code != wlan_notification_acm_connection_complete.0
            && code != wlan_notification_acm_disconnected.0
        {
            return;
        }
        if let Ok(mut listeners) = LISTENERS.lock() {
            listeners.retain(|listener| listener.send(()).is_ok());
        }
    }

    pub fn watch(sender: UnboundedSender<()>) {
        static REGISTERED: Once = Once::new();
        if let Ok(mut listeners) = LISTENERS.lock() {
            listeners.push(sender);
        }
        REGISTERED.call_once(|| {
            let Some(client) = Client::open() else {
                return;
            };
            // SAFETY: the handle is open; `changed` lives as long as the process.
            unsafe {
                WlanRegisterNotification(
                    client.0,
                    WLAN_NOTIFICATION_SOURCE_ACM,
                    true,
                    Some(changed),
                    None,
                    None,
                    None,
                )
            };
            // Closing the handle would end the notifications.
            std::mem::forget(client);
        });
    }
}

#[cfg(target_os = "linux")]
mod linux_wifi {
    use std::time::Duration;

    use tokio::sync::mpsc::UnboundedSender;
    use zbus::zvariant::{OwnedObjectPath, OwnedValue};

    use super::{Network, Reading};

    const SERVICE: &str = "org.freedesktop.NetworkManager";
    const ROOT: &str = "/org/freedesktop/NetworkManager";
    const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
    const WIRELESS: &str = "org.freedesktop.NetworkManager.Device.Wireless";
    const ACCESS_POINT: &str = "org.freedesktop.NetworkManager.AccessPoint";
    const LOOK_AGAIN: Duration = Duration::from_secs(30);

    async fn property(
        bus: &zbus::Connection,
        path: &str,
        interface: &str,
        name: &str,
    ) -> Option<OwnedValue> {
        bus.call_method(
            Some(SERVICE),
            path,
            Some(PROPERTIES),
            "Get",
            &(interface, name),
        )
        .await
        .ok()?
        .body()
        .deserialize()
        .ok()
    }

    pub async fn read() -> Option<Reading> {
        let bus = zbus::Connection::system().await.ok()?;
        let devices = bus
            .call_method(Some(SERVICE), ROOT, Some(SERVICE), "GetDevices", &())
            .await
            .ok()?;
        let devices: Vec<OwnedObjectPath> = devices.body().deserialize().ok()?;
        for device in devices {
            // Only Wi-Fi devices have an access point; "/" stands for none.
            let Some(point) = property(&bus, device.as_str(), WIRELESS, "ActiveAccessPoint").await
            else {
                continue;
            };
            let Ok(point) = OwnedObjectPath::try_from(point) else {
                continue;
            };
            if point.as_str() == "/" {
                continue;
            }
            let name = property(&bus, point.as_str(), ACCESS_POINT, "Ssid").await?;
            let address = property(&bus, point.as_str(), ACCESS_POINT, "HwAddress").await?;
            return Some(Reading::Connected(Network {
                name: String::from_utf8_lossy(&Vec::<u8>::try_from(name).ok()?).into_owned(),
                access_point: String::try_from(address).ok()?.to_lowercase(),
            }));
        }
        Some(Reading::NotConnected)
    }

    pub async fn watch(sender: UnboundedSender<()>) {
        let mut last = None;
        while !sender.is_closed() {
            let now = read().await;
            if now != last {
                last = now;
                let _ = sender.send(());
            }
            tokio::time::sleep(LOOK_AGAIN).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::address_text;

    #[test]
    fn an_address_has_colons_and_two_digits_each() {
        assert_eq!(
            address_text([0, 1, 0xab, 0x10, 0xff, 9]),
            "00:01:ab:10:ff:09"
        );
    }
}
