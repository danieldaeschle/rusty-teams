//! Rooms close by. A Teams Rooms device names itself in a Bluetooth LE advertisement.

use std::time::{Duration, Instant};

use tokio::sync::{mpsc, oneshot};

const MICROSOFT: u16 = 6;
const TEAMS: [u8; 2] = [0x34, 0xf0];
const HEADER_LENGTH: usize = 3;
/// Kind 0 (a room device) in the upper three bits, version 0 in the others.
const ROOM_HEADER: u8 = 0;
const USER_ID_LENGTH: usize = 16;
const CODE_END: usize = USER_ID_LENGTH + 2;
const SURFACE_HUB: u8 = 2;

const NEAR_SIGNAL: i16 = -75;
const BESIDE_SIGNAL: i16 = -50;
const HUB_BESIDE_SIGNAL: i16 = -75;
const FORGET_AFTER: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NearbyRoom {
    pub user_id: String,
    /// Shows the room that we are close to it, so that it takes the call by itself.
    pub code: Option<u16>,
    pub signal: i16,
    pub beside: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NearbyNews {
    Room(NearbyRoom),
    Listening,
    /// There is no Bluetooth here, or it is turned off.
    BluetoothOff,
}

/// Whether a scan does not go on by itself once Bluetooth is turned on again.
pub const ENDS_WITHOUT_BLUETOOTH: bool = !cfg!(target_os = "macos");

/// Runs until it is dropped.
pub struct NearbyScan {
    pub news: mpsc::UnboundedReceiver<NearbyNews>,
    _release: oneshot::Sender<()>,
}

pub fn scan() -> NearbyScan {
    let (sender, news) = mpsc::unbounded_channel();
    let (release, released) = oneshot::channel();
    let failed = sender.clone();
    let started = std::thread::Builder::new()
        .name("nearby-rooms".into())
        .spawn(move || platform::run(sender, released));
    if started.is_err() {
        let _ = failed.send(NearbyNews::BluetoothOff);
    }
    NearbyScan {
        news,
        _release: release,
    }
}

#[cfg_attr(
    not(any(windows, target_os = "linux", target_os = "macos", test)),
    allow(dead_code)
)]
fn room_in(company: u16, data: &[u8], signal: i16) -> Option<NearbyRoom> {
    if company != MICROSOFT || !data.starts_with(&TEAMS) || signal < NEAR_SIGNAL {
        return None;
    }
    let (header, payload) = data.split_at_checked(HEADER_LENGTH)?;
    if header[TEAMS.len()] != ROOM_HEADER {
        return None;
    }
    let user_id = payload.get(..USER_ID_LENGTH)?.try_into().ok()?;
    let code = payload
        .get(USER_ID_LENGTH..CODE_END)
        .map(|code| u16::from_be_bytes([code[0], code[1]]));
    let device = payload.get(CODE_END + 1).or(payload.get(CODE_END));
    let beside_from = match device {
        Some(device) if device >> 4 == SURFACE_HUB => HUB_BESIDE_SIGNAL,
        _ => BESIDE_SIGNAL,
    };
    Some(NearbyRoom {
        user_id: uuid::Uuid::from_bytes_le(user_id).to_string(),
        code,
        signal,
        beside: signal >= beside_from,
    })
}

/// The rooms heard lately, the closest one first.
#[derive(Debug, Default)]
pub struct NearbyRooms(Vec<(NearbyRoom, Instant)>);

impl NearbyRooms {
    /// Whether the room was not in the list.
    pub fn heard(&mut self, room: NearbyRoom, now: Instant) -> bool {
        let known = (self.0.iter_mut()).find(|(known, _)| known.user_id == room.user_id);
        match known {
            Some(entry) => {
                *entry = (room, now);
                false
            }
            None => {
                self.0.push((room, now));
                self.0
                    .sort_by_key(|(room, _)| std::cmp::Reverse(room.signal));
                true
            }
        }
    }

    /// Whether a room is gone.
    pub fn forget_silent(&mut self, now: Instant) -> bool {
        let before = self.0.len();
        self.0
            .retain(|(_, heard)| now.saturating_duration_since(*heard) < FORGET_AFTER);
        self.0.len() != before
    }

    pub fn iter(&self) -> impl Iterator<Item = &NearbyRoom> {
        self.0.iter().map(|(room, _)| room)
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use std::collections::HashMap;

    use futures_util::StreamExt as _;
    use tokio::sync::{mpsc, oneshot};
    use zbus::message::Type;
    use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};
    use zbus::{Connection, MatchRule, MessageStream};

    use super::{NearbyNews, room_in};

    const BLUEZ: &str = "org.bluez";
    const ADAPTER: &str = "org.bluez.Adapter1";
    const DEVICE: &str = "org.bluez.Device1";
    const OBJECTS: &str = "org.freedesktop.DBus.ObjectManager";
    const PROPERTIES: &str = "org.freedesktop.DBus.Properties";

    type Properties = HashMap<String, OwnedValue>;
    type Interfaces = HashMap<String, Properties>;

    #[derive(Default)]
    struct Device {
        data: HashMap<u16, Vec<u8>>,
        signal: Option<i16>,
    }

    impl Device {
        fn update(&mut self, properties: &Properties) {
            if let Some(signal) = properties.get("RSSI") {
                self.signal = i16::try_from(signal).ok();
            }
            let data = (properties.get("ManufacturerData"))
                .and_then(|data| data.try_clone().ok())
                .and_then(|data| HashMap::<u16, OwnedValue>::try_from(data).ok());
            if let Some(data) = data {
                self.data = data
                    .into_iter()
                    .filter_map(|(company, bytes)| Some((company, Vec::try_from(bytes).ok()?)))
                    .collect();
            }
        }
    }

    pub fn run(news: mpsc::UnboundedSender<NearbyNews>, released: oneshot::Receiver<()>) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build();
        let Ok(runtime) = runtime else {
            return;
        };
        runtime.block_on(async {
            tokio::select! {
                result = listen(&news) => {
                    if let Err(error) = result {
                        log::debug!("nearby rooms: {error}");
                    }
                    let _ = news.send(NearbyNews::BluetoothOff);
                }
                // BlueZ stops the search when this connection closes.
                _ = released => {}
            }
        });
    }

    async fn listen(news: &mpsc::UnboundedSender<NearbyNews>) -> zbus::Result<()> {
        let connection = Connection::system().await?;
        let rule = MatchRule::builder()
            .msg_type(Type::Signal)
            .sender(BLUEZ)?
            .build();
        let mut signals = MessageStream::for_match_rule(rule, &connection, None).await?;
        let objects: HashMap<OwnedObjectPath, Interfaces> = connection
            .call_method(Some(BLUEZ), "/", Some(OBJECTS), "GetManagedObjects", &())
            .await?
            .body()
            .deserialize()?;
        let adapter = objects.iter().find(|(_, interfaces)| {
            (interfaces.get(ADAPTER))
                .and_then(|adapter| adapter.get("Powered"))
                .is_some_and(|powered| matches!(**powered, Value::Bool(true)))
        });
        let Some((adapter, _)) = adapter else {
            return Ok(());
        };
        let adapter = adapter.clone();
        let mut devices: HashMap<String, Device> = HashMap::new();
        for (path, interfaces) in &objects {
            if let Some(properties) = interfaces.get(DEVICE) {
                let device = devices.entry(path.to_string()).or_default();
                device.update(properties);
                // It may be from a search long ago.
                device.signal = None;
            }
        }
        let filter = HashMap::from([
            ("Transport", Value::from("le")),
            ("DuplicateData", Value::from(true)),
        ]);
        let (service, interface) = (Some(BLUEZ), Some(ADAPTER));
        connection
            .call_method(
                service,
                &adapter,
                interface,
                "SetDiscoveryFilter",
                &(filter,),
            )
            .await?;
        connection
            .call_method(service, &adapter, interface, "StartDiscovery", &())
            .await?;
        let _ = news.send(NearbyNews::Listening);
        while let Some(signal) = signals.next().await {
            let signal = signal?;
            let (header, body) = (signal.header(), signal.body());
            let changed = match header.interface().map(|name| name.as_str()) {
                Some(OBJECTS) => body
                    .deserialize::<(OwnedObjectPath, Interfaces)>()
                    .ok()
                    .and_then(|(path, mut interfaces)| {
                        Some((path.to_string(), interfaces.remove(DEVICE)?))
                    }),
                Some(PROPERTIES) => {
                    let change = body.deserialize::<(String, Properties, Vec<String>)>();
                    match change {
                        Ok((name, properties, _)) if name == ADAPTER => {
                            let off = (properties.get("Powered"))
                                .is_some_and(|powered| matches!(**powered, Value::Bool(false)));
                            if off && header.path().is_some_and(|path| *path == *adapter) {
                                return Ok(());
                            }
                            None
                        }
                        Ok((name, properties, _)) if name == DEVICE => {
                            header.path().map(|path| (path.to_string(), properties))
                        }
                        _ => None,
                    }
                }
                _ => None,
            };
            let Some((path, properties)) = changed else {
                continue;
            };
            let device = devices.entry(path).or_default();
            device.update(&properties);
            let Some(strength) = device.signal else {
                continue;
            };
            let room =
                (device.data.iter()).find_map(|(company, data)| room_in(*company, data, strength));
            if let Some(room) = room
                && news.send(NearbyNews::Room(room)).is_err()
            {
                return Ok(());
            }
        }
        Ok(())
    }
}

#[cfg(windows)]
mod platform {
    use tokio::sync::{mpsc, oneshot};
    use windows::Devices::Bluetooth::Advertisement::{
        BluetoothLEAdvertisementReceivedEventArgs, BluetoothLEAdvertisementWatcher,
        BluetoothLEAdvertisementWatcherStoppedEventArgs,
    };
    use windows::Foundation::TypedEventHandler;
    use windows::Storage::Streams::DataReader;
    use windows_core::Ref;

    use super::{NearbyNews, NearbyRoom, room_in};

    pub fn run(news: mpsc::UnboundedSender<NearbyNews>, released: oneshot::Receiver<()>) {
        match start(&news) {
            Ok(watcher) => {
                let _ = released.blocking_recv();
                let _ = watcher.Stop();
            }
            Err(error) => {
                log::debug!("nearby rooms: {error}");
                let _ = news.send(NearbyNews::BluetoothOff);
            }
        }
    }

    fn start(
        news: &mpsc::UnboundedSender<NearbyNews>,
    ) -> windows_core::Result<BluetoothLEAdvertisementWatcher> {
        let watcher = BluetoothLEAdvertisementWatcher::new()?;
        let rooms = news.clone();
        watcher.Received(&TypedEventHandler::new(
            move |_, event: Ref<BluetoothLEAdvertisementReceivedEventArgs>| {
                if let Some(event) = event.as_ref()
                    && let Some(room) = room_of(event)?
                {
                    let _ = rooms.send(NearbyNews::Room(room));
                }
                Ok(())
            },
        ))?;
        let stopped = news.clone();
        watcher.Stopped(&TypedEventHandler::new(
            move |_, _: Ref<BluetoothLEAdvertisementWatcherStoppedEventArgs>| {
                let _ = stopped.send(NearbyNews::BluetoothOff);
                Ok(())
            },
        ))?;
        watcher.Start()?;
        Ok(watcher)
    }

    fn room_of(
        event: &BluetoothLEAdvertisementReceivedEventArgs,
    ) -> windows_core::Result<Option<NearbyRoom>> {
        let signal = event.RawSignalStrengthInDBm()?;
        for entry in event.Advertisement()?.ManufacturerData()? {
            let buffer = entry.Data()?;
            let mut data = vec![0; buffer.Length()? as usize];
            DataReader::FromBuffer(&buffer)?.ReadBytes(&mut data)?;
            if let Some(room) = room_in(entry.CompanyId()?, &data, signal) {
                return Ok(Some(room));
            }
        }
        Ok(None)
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use dispatch2::{DispatchQueue, DispatchQueueAttr};
    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, ProtocolObject};
    use objc2::{AllocAnyThread as _, DefinedClass as _, define_class, msg_send};
    use objc2_core_bluetooth::{
        CBAdvertisementDataManufacturerDataKey, CBCentralManager, CBCentralManagerDelegate,
        CBCentralManagerScanOptionAllowDuplicatesKey, CBManagerState, CBPeripheral,
    };
    use objc2_foundation::{
        NSBundle, NSData, NSDictionary, NSNumber, NSObject, NSObjectProtocol, NSString,
    };
    use tokio::sync::{mpsc, oneshot};

    use super::{NearbyNews, room_in};

    /// macOS ends a program that uses Bluetooth without this text, such as one outside a bundle.
    const USAGE_KEY: &str = "NSBluetoothAlwaysUsageDescription";

    define_class!(
        // SAFETY: NSObject has no rules for its subclasses, and this one does not implement Drop.
        #[unsafe(super(NSObject))]
        #[ivars = mpsc::UnboundedSender<NearbyNews>]
        struct Listener;

        unsafe impl NSObjectProtocol for Listener {}

        unsafe impl CBCentralManagerDelegate for Listener {
            #[unsafe(method(centralManagerDidUpdateState:))]
            fn state_changed(&self, central: &CBCentralManager) {
                let state = unsafe { central.state() };
                if state == CBManagerState::PoweredOn {
                    let _ = self.ivars().send(NearbyNews::Listening);
                    let again = NSNumber::new_bool(true);
                    let again: &AnyObject = &again;
                    unsafe {
                        let key = CBCentralManagerScanOptionAllowDuplicatesKey;
                        let options = NSDictionary::from_slices(&[key], &[again]);
                        central.scanForPeripheralsWithServices_options(None, Some(&options));
                    }
                } else if state != CBManagerState::Unknown && state != CBManagerState::Resetting {
                    let _ = self.ivars().send(NearbyNews::BluetoothOff);
                }
            }

            #[unsafe(method(centralManager:didDiscoverPeripheral:advertisementData:RSSI:))]
            fn heard(
                &self,
                _central: &CBCentralManager,
                _device: &CBPeripheral,
                advertisement: &NSDictionary<NSString, AnyObject>,
                signal: &NSNumber,
            ) {
                let key = unsafe { CBAdvertisementDataManufacturerDataKey };
                let Some(data) = advertisement.objectForKey(key) else {
                    return;
                };
                let Ok(data) = data.downcast::<NSData>() else {
                    return;
                };
                let data = data.to_vec();
                let Some((company, data)) = data.split_first_chunk::<2>() else {
                    return;
                };
                let company = u16::from_le_bytes(*company);
                if let Some(room) = room_in(company, data, signal.shortValue()) {
                    let _ = self.ivars().send(NearbyNews::Room(room));
                }
            }
        }
    );

    impl Listener {
        fn new(news: mpsc::UnboundedSender<NearbyNews>) -> Retained<Self> {
            let this = Self::alloc().set_ivars(news);
            unsafe { msg_send![super(this), init] }
        }
    }

    pub fn run(news: mpsc::UnboundedSender<NearbyNews>, released: oneshot::Receiver<()>) {
        let usage =
            NSBundle::mainBundle().objectForInfoDictionaryKey(&NSString::from_str(USAGE_KEY));
        if usage.is_none() {
            let _ = news.send(NearbyNews::BluetoothOff);
            return;
        }
        let listener = Listener::new(news);
        let queue = DispatchQueue::new("nearby-rooms", DispatchQueueAttr::SERIAL);
        let central = unsafe {
            CBCentralManager::initWithDelegate_queue(
                CBCentralManager::alloc(),
                Some(ProtocolObject::from_ref(&*listener)),
                Some(&queue),
            )
        };
        let _ = released.blocking_recv();
        unsafe {
            central.stopScan();
            central.setDelegate(None);
        }
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
mod platform {
    use tokio::sync::{mpsc, oneshot};

    use super::NearbyNews;

    pub fn run(news: mpsc::UnboundedSender<NearbyNews>, _released: oneshot::Receiver<()>) {
        let _ = news.send(NearbyNews::BluetoothOff);
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{NearbyRoom, NearbyRooms, room_in};

    const USER_ID: &str = "00112233-4455-6677-8899-aabbccddeeff";

    fn packet(header: u8, rest: &[u8]) -> Vec<u8> {
        let id = [
            0x33, 0x22, 0x11, 0x00, 0x55, 0x44, 0x77, 0x66, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd,
            0xee, 0xff,
        ];
        [&[0x34, 0xf0, header], &id[..], rest].concat()
    }

    fn room(user_id: &str, signal: i16) -> NearbyRoom {
        NearbyRoom {
            user_id: user_id.into(),
            code: None,
            signal,
            beside: false,
        }
    }

    #[test]
    fn a_room_device_names_its_account_and_its_code() {
        let found = room_in(6, &packet(0, &[0x12, 0x34]), -60).unwrap();
        assert_eq!(found.user_id, USER_ID);
        assert_eq!(found.code, Some(0x1234));
        assert!(!found.beside);
        assert!(room_in(6, &packet(0, &[0, 1]), -50).unwrap().beside);
        assert_eq!(room_in(6, &packet(0, &[]), -60).unwrap().code, None);
    }

    #[test]
    fn a_surface_hub_counts_as_beside_from_further_away() {
        for rest in [&[0, 1, 0x20][..], &[0, 1, 0, 0x20]] {
            assert!(room_in(6, &packet(0, rest), -75).unwrap().beside);
        }
        assert!(
            !room_in(6, &packet(0, &[0, 1, 0x20, 0]), -75)
                .unwrap()
                .beside
        );
    }

    #[test]
    fn other_devices_and_far_rooms_are_left_out() {
        assert_eq!(room_in(76, &packet(0, &[0, 1]), -40), None);
        assert_eq!(room_in(6, &packet(0, &[0, 1]), -76), None);
        assert_eq!(room_in(6, &packet(1 << 5, &[0, 1]), -40), None);
        assert_eq!(room_in(6, &packet(1, &[0, 1]), -40), None);
        assert_eq!(room_in(6, &packet(0, &[])[..12], -40), None);
        assert_eq!(room_in(6, &[0x34, 0xf0], -40), None);
        assert_eq!(room_in(6, &[1, 9, 32], -40), None);
    }

    #[test]
    fn the_closest_room_comes_first_and_a_silent_one_goes() {
        let start = Instant::now();
        let mut rooms = NearbyRooms::default();
        assert!(rooms.heard(room("far", -70), start));
        assert!(rooms.heard(room("close", -55), start));
        let ids = |rooms: &NearbyRooms| -> Vec<String> {
            rooms.iter().map(|room| room.user_id.clone()).collect()
        };
        assert_eq!(ids(&rooms), ["close", "far"]);
        let later = start + Duration::from_secs(20);
        assert!(!rooms.heard(room("far", -72), later));
        assert!(!rooms.forget_silent(later));
        assert!(rooms.forget_silent(start + Duration::from_secs(31)));
        assert_eq!(ids(&rooms), ["far"]);
    }
}
