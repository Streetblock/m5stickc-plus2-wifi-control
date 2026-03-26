#![no_std]
#![no_main]

extern crate alloc;

use alloc::string::String;
use core::{cell::RefCell, fmt::Write as _};

use embassy_executor::Spawner;
use embassy_net::{
    Config as NetConfig, Runner, Stack, StackResources, StaticConfigV4, tcp::TcpSocket,
    udp::{PacketMetadata as UdpPacketMetadata, UdpSocket},
};
use embassy_sync::{
    blocking_mutex::{Mutex, raw::CriticalSectionRawMutex},
    signal::Signal,
};
use embassy_time::{Duration, Timer};
use embedded_io_async::Write;
use esp_backtrace as _;
use esp_hal::{
    clock::CpuClock,
    gpio::{Level, Output, OutputConfig},
    rng::Rng,
    system::software_reset,
    timer::timg::TimerGroup,
};
use esp_println::println;
use esp_wifi::{
    EspWifiController,
    init as wifi_init,
    wifi::{
        event, event::EventExt, AccessPointConfiguration, AuthMethod, Configuration,
        WifiController, WifiDevice, new,
    },
};
use heapless::{String as HString, Vec};
use smoltcp::wire::{IpAddress, IpEndpoint, Ipv4Address, Ipv4Cidr};
use static_cell::StaticCell;
use esp_rom_sys::rom::spiflash::{
    ESP_ROM_SPIFLASH_RESULT_OK, esp_rom_spiflash_erase_sector, esp_rom_spiflash_read,
    esp_rom_spiflash_unlock, esp_rom_spiflash_write,
};

esp_bootloader_esp_idf::esp_app_desc!();

const AP_SSID: &str = "M5StickCPlus2";
const AP_PASSWORD: &str = "M5StickC2!";
const AP_CHANNEL: u8 = 6;
const AP_MAX_CONNECTIONS: u16 = 4;
const AP_IP: [u8; 4] = [192, 168, 4, 1];
const AP_PREFIX_LEN: u8 = 24;
const HTTP_PORT: u16 = 80;
const DHCP_SERVER_PORT: u16 = 67;
const DHCP_CLIENT_PORT: u16 = 68;
const DHCP_LEASE_TIME_SECS: u32 = 86_400;
const DHCP_RENEWAL_TIME_SECS: u32 = 43_200;
const DHCP_REBIND_TIME_SECS: u32 = 75_600;
const DHCP_POOL_START: u8 = 20;
const DHCP_POOL_SIZE: u8 = 180;
const DHCP_MAGIC_NUMBER: u32 = 0x6382_5363;
const DHCP_OPTIONS_OFFSET: usize = 240;
const DHCP_MIN_PACKET_LEN: usize = 244;
const DHCP_OPT_SUBNET_MASK: u8 = 1;
const DHCP_OPT_ROUTER: u8 = 3;
const DHCP_OPT_DNS_SERVER: u8 = 6;
const DHCP_OPT_BROADCAST_ADDRESS: u8 = 28;
const DHCP_OPT_REQUESTED_IP: u8 = 50;
const DHCP_OPT_IP_LEASE_TIME: u8 = 51;
const DHCP_OPT_MESSAGE_TYPE: u8 = 53;
const DHCP_OPT_SERVER_IDENTIFIER: u8 = 54;
const DHCP_OPT_RENEWAL_TIME: u8 = 58;
const DHCP_OPT_REBINDING_TIME: u8 = 59;
const DHCP_OPT_END: u8 = 255;
const DHCP_OP_REQUEST: u8 = 1;
const DHCP_OP_REPLY: u8 = 2;
const DHCP_HTYPE_ETHERNET: u8 = 1;
const DHCP_HLEN_ETHERNET: u8 = 6;
const DHCP_FLAG_BROADCAST: u16 = 0x8000;
const DHCP_FIELD_OP: usize = 0;
const DHCP_FIELD_HTYPE: usize = 1;
const DHCP_FIELD_HLEN: usize = 2;
const DHCP_FIELD_XID: core::ops::Range<usize> = 4..8;
const DHCP_FIELD_FLAGS: core::ops::Range<usize> = 10..12;
const DHCP_FIELD_CIADDR: core::ops::Range<usize> = 12..16;
const DHCP_FIELD_YIADDR: core::ops::Range<usize> = 16..20;
const DHCP_FIELD_SIADDR: core::ops::Range<usize> = 20..24;
const DHCP_FIELD_CHADDR: core::ops::Range<usize> = 28..34;
const DHCP_FIELD_MAGIC: core::ops::Range<usize> = 236..240;
const AP_NETMASK: [u8; 4] = [255, 255, 255, 0];
const AP_BROADCAST: [u8; 4] = [192, 168, 4, 255];
const MAX_CLIENTS: usize = 8;
const CONFIG_PARTITION_OFFSET: u32 = 0x7F_0000;
const CONFIG_RECORD_SIZE: usize = 256;
const CONFIG_RECORD_LEGACY_SIZE: usize = 128;
const CONFIG_RECORD_MAGIC: u32 = 0x4D35_4346;
const CONFIG_RECORD_VERSION: u8 = 3;
const CONFIG_FLASH_SECTOR_SIZE: u32 = 4096;
const STA_CONNECT_TIMEOUT_SECS: u64 = 15;

static APP_STATE: Mutex<CriticalSectionRawMutex, RefCell<AppState>> =
    Mutex::new(RefCell::new(AppState::new()));
static CONFIG_SIGNAL: Signal<CriticalSectionRawMutex, ApSettings> = Signal::new();
static LED_SIGNAL: Signal<CriticalSectionRawMutex, u8> = Signal::new();

macro_rules! mk_static {
    ($t:ty, $val:expr) => {{
        static STATIC_CELL: StaticCell<$t> = StaticCell::new();
        STATIC_CELL.uninit().write($val)
    }};
}

#[derive(Clone, PartialEq, Eq)]
struct ApSettings {
    ap_ssid: HString<32>,
    ap_password: HString<64>,
    sta_ssid: HString<32>,
    sta_password: HString<64>,
    wifi_mode: WifiModeSetting,
    led_enabled: bool,
}

#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum WifiModeSetting {
    Auto,
    ApOnly,
    Client,
}

impl WifiModeSetting {
    fn code(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::ApOnly => "ap",
            Self::Client => "client",
        }
    }

    fn from_code(value: &str) -> Option<Self> {
        match value {
            "auto" => Some(Self::Auto),
            "ap" => Some(Self::ApOnly),
            "client" => Some(Self::Client),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RuntimeNetworkMode {
    Booting,
    AccessPoint,
    Client,
    FallbackAccessPoint,
}

#[derive(Clone, Copy)]
enum UiLanguage {
    De,
    En,
}

impl UiLanguage {
    fn code(self) -> &'static str {
        match self {
            Self::De => "de",
            Self::En => "en",
        }
    }

    fn from_code(value: &str) -> Option<Self> {
        match value {
            "de" | "de-de" | "de-at" | "de-ch" => Some(Self::De),
            "en" | "en-us" | "en-gb" => Some(Self::En),
            _ => None,
        }
    }
}

struct UiText {
    title_badge: &'static str,
    intro: &'static str,
    section_network: &'static str,
    section_clients: &'static str,
    section_connected_clients: &'static str,
    section_ap_credentials: &'static str,
    ap_ip: &'static str,
    device_ip: &'static str,
    sta_ip: &'static str,
    client_ip: &'static str,
    active_ssid: &'static str,
    home_ssid: &'static str,
    security: &'static str,
    wifi_mode: &'static str,
    runtime_mode: &'static str,
    upstream_status: &'static str,
    connected_devices: &'static str,
    known_entries: &'static str,
    dhcp_range: &'static str,
    status: &'static str,
    mac: &'static str,
    ip: &'static str,
    no_clients: &'static str,
    ap_ssid_label: &'static str,
    ap_password_label: &'static str,
    ap_password_placeholder: &'static str,
    sta_ssid_label: &'static str,
    sta_password_label: &'static str,
    sta_password_placeholder: &'static str,
    wifi_mode_auto: &'static str,
    wifi_mode_ap_only: &'static str,
    wifi_mode_client: &'static str,
    led_toggle_label: &'static str,
    led_toggle_help: &'static str,
    reset_title: &'static str,
    reset_help: &'static str,
    reset_button: &'static str,
    config_current: &'static str,
    config_pending: &'static str,
    save_button: &'static str,
    online: &'static str,
    offline: &'static str,
    enabled: &'static str,
    disabled: &'static str,
    unknown_ip: &'static str,
    no_lease: &'static str,
    not_configured: &'static str,
    disconnected: &'static str,
    runtime_booting: &'static str,
    runtime_ap: &'static str,
    runtime_client: &'static str,
    runtime_fallback_ap: &'static str,
    lang_de: &'static str,
    lang_en: &'static str,
    message_bad_request: &'static str,
    message_no_change: &'static str,
    message_saved: &'static str,
    message_reset: &'static str,
    message_not_found: &'static str,
    led_status: &'static str,
    restart_wait: &'static str,
    restart_countdown: &'static str,
    restart_retry: &'static str,
    restart_client_hint: &'static str,
}

#[derive(Clone, Copy, Debug)]
enum ApSettingsError {
    EmptyApSsid,
    ApSsidTooLong,
    ApPasswordLength,
    StaSsidTooLong,
    StaPasswordLength,
    StoreApSsid,
    StoreApPassword,
    StoreStaSsid,
    StoreStaPassword,
}

#[derive(Clone, Copy)]
enum SettingsFormError {
    MissingApSsid,
    InvalidApSsid,
    InvalidApPassword,
    InvalidStaSsid,
    InvalidStaPassword,
    InvalidMode,
    Settings(ApSettingsError),
}

impl ApSettings {
    const fn empty() -> Self {
        Self {
            ap_ssid: HString::new(),
            ap_password: HString::new(),
            sta_ssid: HString::new(),
            sta_password: HString::new(),
            wifi_mode: WifiModeSetting::ApOnly,
            led_enabled: true,
        }
    }

    fn new(ssid: &str, password: &str) -> Result<Self, ApSettingsError> {
        Self::new_full(ssid, password, WifiModeSetting::ApOnly, "", "", true)
    }

    fn new_full(
        ap_ssid: &str,
        ap_password: &str,
        wifi_mode: WifiModeSetting,
        sta_ssid: &str,
        sta_password: &str,
        led_enabled: bool,
    ) -> Result<Self, ApSettingsError> {
        if ap_ssid.is_empty() {
            return Err(ApSettingsError::EmptyApSsid);
        }
        if ap_ssid.len() > 32 {
            return Err(ApSettingsError::ApSsidTooLong);
        }
        if ap_password.len() < 8 || ap_password.len() > 63 {
            return Err(ApSettingsError::ApPasswordLength);
        }
        if sta_ssid.len() > 32 {
            return Err(ApSettingsError::StaSsidTooLong);
        }
        if !sta_ssid.is_empty() && !sta_password.is_empty() && !(8..=63).contains(&sta_password.len()) {
            return Err(ApSettingsError::StaPasswordLength);
        }

        let mut ap_ssid_buf = HString::<32>::new();
        let mut ap_password_buf = HString::<64>::new();
        let mut sta_ssid_buf = HString::<32>::new();
        let mut sta_password_buf = HString::<64>::new();
        ap_ssid_buf
            .push_str(ap_ssid)
            .map_err(|_| ApSettingsError::StoreApSsid)?;
        ap_password_buf
            .push_str(ap_password)
            .map_err(|_| ApSettingsError::StoreApPassword)?;
        sta_ssid_buf
            .push_str(sta_ssid)
            .map_err(|_| ApSettingsError::StoreStaSsid)?;
        sta_password_buf
            .push_str(sta_password)
            .map_err(|_| ApSettingsError::StoreStaPassword)?;

        Ok(Self {
            ap_ssid: ap_ssid_buf,
            ap_password: ap_password_buf,
            sta_ssid: sta_ssid_buf,
            sta_password: sta_password_buf,
            wifi_mode,
            led_enabled,
        })
    }

    fn has_sta_credentials(&self) -> bool {
        !self.sta_ssid.is_empty()
    }

    fn station_auth_method(&self) -> AuthMethod {
        if self.sta_password.is_empty() {
            AuthMethod::None
        } else {
	    // Downgrade auf striktes WPA2 für bessere ESP32-Kompatibilität
            AuthMethod::WPA2Personal //WPA2WPA3Personal
        }
    }
}

fn default_ap_settings() -> ApSettings {
    ApSettings::new(AP_SSID, AP_PASSWORD).expect("Ungueltige Default-AP-Konfiguration")
}

#[derive(Clone, Copy)]
struct ClientEntry {
    mac: [u8; 6],
    ip: Option<Ipv4Address>,
    connected: bool,
}

struct AppState {
    settings: ApSettings,
    clients: [Option<ClientEntry>; MAX_CLIENTS],
    runtime_mode: RuntimeNetworkMode,
    ap_active: bool,
    sta_connected: bool,
    sta_ip: Option<Ipv4Address>,
}

impl AppState {
    const fn new() -> Self {
        Self {
            settings: ApSettings::empty(),
            clients: [None; MAX_CLIENTS],
            runtime_mode: RuntimeNetworkMode::Booting,
            ap_active: false,
            sta_connected: false,
            sta_ip: None,
        }
    }

    fn clear_clients(&mut self) {
        self.clients = [None; MAX_CLIENTS];
    }

    fn set_client_connected(&mut self, mac: [u8; 6], connected: bool) {
        if let Some(entry) = self
            .clients
            .iter_mut()
            .filter_map(Option::as_mut)
            .find(|entry| entry.mac == mac)
        {
            entry.connected = connected;
            return;
        }

        if connected {
            self.insert_client(ClientEntry {
                mac,
                ip: None,
                connected,
            });
        }
    }

    fn set_client_ip(&mut self, mac: [u8; 6], ip: Ipv4Address) {
        if let Some(entry) = self
            .clients
            .iter_mut()
            .filter_map(Option::as_mut)
            .find(|entry| entry.mac == mac)
        {
            entry.ip = Some(ip);
            return;
        }

        self.insert_client(ClientEntry {
            mac,
            ip: Some(ip),
            connected: false,
        });
    }

    fn insert_client(&mut self, entry: ClientEntry) {
        if let Some(slot) = self.clients.iter_mut().find(|slot| slot.is_none()) {
            *slot = Some(entry);
            return;
        }

        if let Some(slot) = self
            .clients
            .iter_mut()
            .find(|slot| slot.as_ref().is_some_and(|client| !client.connected))
        {
            *slot = Some(entry);
            return;
        }

        self.clients[0] = Some(entry);
    }
}

#[derive(Clone)]
struct AppSnapshot {
    settings: ApSettings,
    clients: [Option<ClientEntry>; MAX_CLIENTS],
    runtime_mode: RuntimeNetworkMode,
    ap_active: bool,
    sta_connected: bool,
    sta_ip: Option<Ipv4Address>,
}

#[embassy_executor::task(pool_size = 2)]
async fn net_task(mut runner: Runner<'static, WifiDevice<'static>>) -> ! {
    runner.run().await
}

#[embassy_executor::task]
async fn led_task(mut led: Output<'static>) -> ! {
    led.set_low();

    loop {
        let pulses = LED_SIGNAL.wait().await;
        if !with_state(|state| state.settings.led_enabled) {
            led.set_low();
            continue;
        }

        for _ in 0..pulses.max(1) {
            led.set_high();
            Timer::after(Duration::from_millis(120)).await;
            led.set_low();
            Timer::after(Duration::from_millis(120)).await;
        }
    }
}

#[embassy_executor::task]
async fn wifi_manager_task(
    mut controller: WifiController<'static>,
    sta_stack: Stack<'static>,
    initial: ApSettings,
) -> ! {
    let active_settings = start_wifi_with_boot_fallback(&mut controller, sta_stack, initial).await;
    with_state(|state| {
        state.settings = active_settings.clone();
    });

    loop {
        let settings = CONFIG_SIGNAL.wait().await;
        println!(
            "Neue WLAN-Einstellungen: AP={} Modus={} Heimnetz={}",
            settings.ap_ssid.as_str(),
            settings.wifi_mode.code(),
            settings.sta_ssid.as_str()
        );

        with_state(|state| {
            state.settings = settings.clone();
            state.runtime_mode = RuntimeNetworkMode::Booting;
            state.ap_active = false;
            state.sta_connected = false;
            state.sta_ip = None;
            state.clear_clients();
        });

	// FIX: WLAN stoppen, bevor in den Flash geschrieben wird!
        println!("WiFi: stopping controller before flash write...");
        let _ = controller.stop_async().await;

        if let Err(err) = save_persisted_settings(&settings) {
            println!("Konnte Konfiguration nicht speichern: {err}");
            continue;
        }

        println!("WLAN-Konfiguration gespeichert, starte Geraet neu");
        signal_led_event(2);
        Timer::after(Duration::from_millis(500)).await;
        software_reset();
    }
}

#[embassy_executor::task]
async fn dhcp_task(stack: Stack<'static>) -> ! {
    let mut rx_meta = [UdpPacketMetadata::EMPTY; 8];
    let mut tx_meta = [UdpPacketMetadata::EMPTY; 8];
    let mut rx_buffer = [0; 2048];
    let mut tx_buffer = [0; 2048];
    let mut packet_buffer = [0; 1024];
    let mut response_buffer = [0; 512];

    let mut socket = UdpSocket::new(
        stack,
        &mut rx_meta,
        &mut rx_buffer,
        &mut tx_meta,
        &mut tx_buffer,
    );
    socket
        .bind(DHCP_SERVER_PORT)
        .expect("DHCP Socket konnte nicht gebunden werden");

    println!("DHCP-Server aktiv");

    loop {
        let (len, _) = match socket.recv_from(&mut packet_buffer).await {
            Ok(value) => value,
            Err(err) => {
                println!("DHCP recv Fehler: {:?}", err);
                continue;
            }
        };

        let Some(reply) = build_dhcp_response(&packet_buffer[..len], &mut response_buffer) else {
            continue;
        };

        with_state(|state| state.set_client_ip(reply.client_mac, reply.client_ip));

        if let Err(err) = socket.send_to(reply.bytes, reply.endpoint).await {
            println!("DHCP send Fehler: {:?}", err);
        }
    }
}

#[embassy_executor::task(pool_size = 2)]
async fn http_task(stack: Stack<'static>) -> ! {
    serve_http(stack).await
}

#[embassy_executor::task]
async fn status_task(sta_stack: Stack<'static>) -> ! {
    let mut last_ip = None;
    loop {
        let sta_ip = sta_stack.config_v4().map(|config| config.address.address());
        if sta_ip != last_ip {
            match sta_ip {
                Some(ip) => println!("STA DHCP IP: {ip}"),
                None => println!("STA DHCP IP: none"),
            }
            last_ip = sta_ip;
        }
        with_state(|state| state.sta_ip = sta_ip);
        Timer::after(Duration::from_millis(750)).await;
    }
}

#[esp_hal_embassy::main]
async fn main(spawner: Spawner) {
    let config = esp_hal::Config::default().with_cpu_clock(CpuClock::max());
    let peripherals = esp_hal::init(config);

    esp_alloc::heap_allocator!(#[unsafe(link_section = ".dram2_uninit")] size: 96 * 1024);

    let _hold = Output::new(peripherals.GPIO4, Level::High, OutputConfig::default());
    let led = Output::new(peripherals.GPIO19, Level::Low, OutputConfig::default());

    let timg0 = TimerGroup::new(peripherals.TIMG0);
    esp_hal_embassy::init(timg0.timer0);

    let wifi = &*mk_static!(
        EspWifiController<'static>,
        wifi_init(timg0.timer1, Rng::new(peripherals.RNG)).expect("WiFi init fehlgeschlagen")
    );

    let default_settings = default_ap_settings();
    let initial_settings = match load_persisted_settings() {
        Some(settings) => {
            println!("Persistierte AP-Konfiguration geladen");
            settings
        }
        None => default_settings,
    };
    with_state(|state| {
        state.settings = initial_settings.clone();
        state.clear_clients();
        state.runtime_mode = RuntimeNetworkMode::Booting;
        state.ap_active = false;
        state.sta_connected = false;
        state.sta_ip = None;
    });
    register_wifi_event_handlers();

    let (wifi_controller, interfaces) =
        new(wifi, peripherals.WIFI).expect("WiFi-Interface konnte nicht erstellt werden");

    let ap_net_config = NetConfig::ipv4_static(StaticConfigV4 {
        address: Ipv4Cidr::new(ipv4_from(AP_IP), AP_PREFIX_LEN),
        gateway: None,
        dns_servers: Vec::new(),
    });

    let sta_net_config = NetConfig::dhcpv4(Default::default());

    let seed = 0x4d355354_504c5553_32485454_50534552u128 as u64;
    let (ap_stack, ap_runner) = embassy_net::new(
        interfaces.ap,
        ap_net_config,
        mk_static!(StackResources<6>, StackResources::<6>::new()),
        seed,
    );
    let (sta_stack, sta_runner) = embassy_net::new(
        interfaces.sta,
        sta_net_config,
        mk_static!(StackResources<4>, StackResources::<4>::new()),
        seed ^ 0xA55A_55AA_00FF_0FF0,
    );

    spawner.must_spawn(net_task(ap_runner));
    spawner.must_spawn(net_task(sta_runner));
    spawner.must_spawn(led_task(led));
    spawner.must_spawn(wifi_manager_task(wifi_controller, sta_stack, initial_settings.clone()));
    spawner.must_spawn(dhcp_task(ap_stack));
    spawner.must_spawn(http_task(ap_stack));
    spawner.must_spawn(http_task(sta_stack));
    spawner.must_spawn(status_task(sta_stack));

    println!("Setup-SSID: {}", initial_settings.ap_ssid.as_str());
    println!("Setup-Passwort: {}", initial_settings.ap_password.as_str());
    println!("Setup-UI: http://{}.{}.{}.{}/", AP_IP[0], AP_IP[1], AP_IP[2], AP_IP[3]);

    loop {
        Timer::after(Duration::from_secs(3600)).await;
    }
}

fn register_wifi_event_handlers() {
    event::ApStart::update_handler(|_| {
        println!("WiFi Event: AP started");
        with_state(|state| state.ap_active = true);
    });

    event::ApStop::update_handler(|_| {
        println!("WiFi Event: AP stopped");
        with_state(|state| {
            state.ap_active = false;
            state.clear_clients();
        });
    });

    event::ApStaconnected::update_handler(|event| {
        println!(
            "WiFi Event: AP client connected {:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
            event.0.mac[0],
            event.0.mac[1],
            event.0.mac[2],
            event.0.mac[3],
            event.0.mac[4],
            event.0.mac[5]
        );
        with_state(|state| state.set_client_connected(event.0.mac, true));
        signal_led_event(1);
    });

    event::ApStadisconnected::update_handler(|event| {
        println!(
            "WiFi Event: AP client disconnected {:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
            event.0.mac[0],
            event.0.mac[1],
            event.0.mac[2],
            event.0.mac[3],
            event.0.mac[4],
            event.0.mac[5]
        );
        with_state(|state| state.set_client_connected(event.0.mac, false));
    });

    event::StaConnected::update_handler(|_| {
        println!("WiFi Event: STA connected");
        with_state(|state| state.sta_connected = true);
    });

    event::StaDisconnected::update_handler(|_| {
        println!("WiFi Event: STA disconnected");
        with_state(|state| {
            state.sta_connected = false;
            state.sta_ip = None;
        });
    });
}

fn signal_led_event(pulses: u8) {
    if with_state(|state| state.settings.led_enabled) {
        LED_SIGNAL.signal(pulses.max(1));
    }
}

async fn apply_ap_settings(
    controller: &mut WifiController<'static>,
    settings: &ApSettings,
) -> Result<(), esp_wifi::wifi::WifiError> {
    println!("WiFi: switching to AP mode, SSID={}", settings.ap_ssid.as_str());
    if controller.is_started()? {
        controller.stop_async().await?;
    }

    controller.set_configuration(&Configuration::AccessPoint(AccessPointConfiguration {
        ssid: String::from(settings.ap_ssid.as_str()),
        ssid_hidden: false,
        channel: AP_CHANNEL,
        secondary_channel: None,
        protocols: Default::default(),
        auth_method: AuthMethod::WPA2Personal,
        password: String::from(settings.ap_password.as_str()),
        max_connections: AP_MAX_CONNECTIONS,
    }))?;

    controller.start_async().await
}

async fn apply_sta_settings(
    controller: &mut WifiController<'static>,
    settings: &ApSettings,
) -> Result<(), esp_wifi::wifi::WifiError> {
    println!(
        "WiFi: switching to Client mode, home SSID={}, auth={:?}",
        settings.sta_ssid.as_str(),
        settings.station_auth_method()
    );
    if controller.is_started()? {
        controller.stop_async().await?;
    }

    controller.set_configuration(&Configuration::Client(
        esp_wifi::wifi::ClientConfiguration {
            ssid: String::from(settings.sta_ssid.as_str()),
            bssid: None,
            auth_method: settings.station_auth_method(),
            password: String::from(settings.sta_password.as_str()),
            channel: None,
        },
    ))?;

    controller.start_async().await?;

    // Dem WLAN-Chip eine halbe Sekunde Zeit geben, 
    // bevor er das Heimnetz anfunkt
    embassy_time::Timer::after(embassy_time::Duration::from_millis(500)).await;

    controller.connect_async().await
}

async fn apply_mixed_settings(
    controller: &mut WifiController<'static>,
    settings: &ApSettings,
) -> Result<(), esp_wifi::wifi::WifiError> {
    
    // NEU: Vor dem Starten den Kanal des Heim-WLANs ermitteln
    let target_channel = scan_for_target_channel(controller, settings.sta_ssid.as_str())
        .await
        .unwrap_or(AP_CHANNEL); // Fallback auf Kanal 6, falls nicht gefunden

    println!(
        "WiFi: switching to Auto/Mixed mode, AP SSID={}, home SSID={}, auth={:?}, channel={}",
        settings.ap_ssid.as_str(),
        settings.sta_ssid.as_str(),
        settings.station_auth_method(),
        target_channel
    );

    if controller.is_started()? {
        controller.stop_async().await?;
    }

    controller.set_configuration(&Configuration::Mixed(
        esp_wifi::wifi::ClientConfiguration {
            ssid: String::from(settings.sta_ssid.as_str()),
            bssid: None,
            auth_method: settings.station_auth_method(),
            password: String::from(settings.sta_password.as_str()),
            channel: None,
        },
        AccessPointConfiguration {
            ssid: String::from(settings.ap_ssid.as_str()),
            ssid_hidden: false,
            // HIER WIRD DER KANAL NUN DYNAMISCH ANGEPASST:
            channel: target_channel, 
            secondary_channel: None,
            protocols: Default::default(),
            auth_method: AuthMethod::WPA2Personal,
            password: String::from(settings.ap_password.as_str()),
            max_connections: AP_MAX_CONNECTIONS,
        },
    ))?;

    controller.start_async().await?;
    controller.connect_async().await
}

async fn wait_for_sta_ip(sta_stack: Stack<'static>, timeout: Duration) -> bool {
    let started = embassy_time::Instant::now();
    while embassy_time::Instant::now() - started < timeout {
        if let Some(config) = sta_stack.config_v4() {
            println!("WiFi: STA received DHCP configuration {}", config.address.address());
            return true;
        }
        Timer::after(Duration::from_millis(250)).await;
    }
    println!("WiFi: STA did not receive DHCP configuration in time");
    false
}


async fn scan_for_target_channel(
    controller: &mut WifiController<'static>,
    target_ssid: &str,
) -> Option<u8> {
    println!("Scanne WLAN-Umgebung nach Kanal für SSID: {}", target_ssid);

    // 1. Controller stoppen, falls er noch läuft
    if controller.is_started().unwrap_or(false) {
        let _ = controller.stop_async().await;
    }

    // 2. Leere Konfiguration setzen, nur um den Scan-Modus zu ermöglichen
    let dummy_config = esp_wifi::wifi::ClientConfiguration {
        ssid: String::new(),
        bssid: None,
        auth_method: AuthMethod::None,
        password: String::new(),
        channel: None,
    };
    let _ = controller.set_configuration(&Configuration::Client(dummy_config));
    
    if controller.start_async().await.is_err() {
        println!("Konnte WLAN für Scan nicht starten");
        return None;
    }

    // 3. Nach Netzwerken suchen (wir fordern maximal 10 an)
    let found_channel = match controller.scan_n_async(10).await { // <-- Änderung: 10 als Argument
        Ok(networks) => { // <-- Änderung: Nur noch 'networks', kein Tupel mehr
            let mut ch = None;
            for ap in networks {
                if ap.ssid.as_str() == target_ssid {
                    println!("WiFi: target network found on channel {}", ap.channel);
                    ch = Some(ap.channel);
                    break;
                }
            }
            ch
        }
        Err(err) => {
            println!("WLAN Scan fehlgeschlagen: {:?}", err);
            None
        }
    };

    let _ = controller.stop_async().await;
    found_channel
}


async fn apply_wifi_settings_with_fallback(
    controller: &mut WifiController<'static>,
    sta_stack: Stack<'static>,
    settings: &ApSettings,
) -> Result<RuntimeNetworkMode, esp_wifi::wifi::WifiError> {
    match settings.wifi_mode {
        WifiModeSetting::ApOnly => {
            apply_ap_settings(controller, settings).await?;
            with_state(|state| {
                state.runtime_mode = RuntimeNetworkMode::AccessPoint;
                state.sta_connected = false;
                state.sta_ip = None;
            });
            Ok(RuntimeNetworkMode::AccessPoint)
        }
        WifiModeSetting::Auto => {
            if !settings.has_sta_credentials() {
                apply_ap_settings(controller, settings).await?;
                with_state(|state| {
                    state.runtime_mode = RuntimeNetworkMode::FallbackAccessPoint;
                    state.sta_connected = false;
                    state.sta_ip = None;
                });
                return Ok(RuntimeNetworkMode::FallbackAccessPoint);
            }

            match embassy_time::with_timeout(
                Duration::from_secs(STA_CONNECT_TIMEOUT_SECS),
                apply_mixed_settings(controller, settings),
            )
            .await
            {
                Ok(Ok(())) => {
                    if wait_for_sta_ip(sta_stack, Duration::from_secs(20)).await {
                        with_state(|state| {
                            state.runtime_mode = RuntimeNetworkMode::Client;
                            state.clear_clients();
                        });
                        Ok(RuntimeNetworkMode::Client)
                    } else {
                        println!("Auto-Modus: Keine DHCP-IP erhalten, schalte zurueck auf AP only");
                        apply_ap_settings(controller, settings).await?;
                        with_state(|state| {
                            state.runtime_mode = RuntimeNetworkMode::FallbackAccessPoint;
                            state.sta_connected = false;
                            state.sta_ip = None;
                        });
                        Ok(RuntimeNetworkMode::FallbackAccessPoint)
                    }
                }
                Ok(Err(err)) => {
                    println!(
                        "Auto-Modus: Client-Verbindung fehlgeschlagen, Setup-AP bleibt aktiv: {:?}",
                        err
                    );
                    apply_ap_settings(controller, settings).await?;
                    with_state(|state| {
                        state.runtime_mode = RuntimeNetworkMode::FallbackAccessPoint;
                        state.sta_connected = false;
                        state.sta_ip = None;
                    });
                    Ok(RuntimeNetworkMode::FallbackAccessPoint)
                }
                Err(_) => {
                    println!("Auto-Modus: Client-Verbindung Timeout, Setup-AP bleibt aktiv");
                    apply_ap_settings(controller, settings).await?;
                    with_state(|state| {
                        state.runtime_mode = RuntimeNetworkMode::FallbackAccessPoint;
                        state.sta_connected = false;
                        state.sta_ip = None;
                    });
                    Ok(RuntimeNetworkMode::FallbackAccessPoint)
                }
            }
        }
        WifiModeSetting::Client => {
            if !settings.has_sta_credentials() {
                apply_ap_settings(controller, settings).await?;
                with_state(|state| {
                    state.runtime_mode = RuntimeNetworkMode::FallbackAccessPoint;
                    state.sta_connected = false;
                    state.sta_ip = None;
                });
                return Ok(RuntimeNetworkMode::FallbackAccessPoint);
            }

            match embassy_time::with_timeout(
                Duration::from_secs(STA_CONNECT_TIMEOUT_SECS),
                apply_sta_settings(controller, settings),
            )
            .await
            {
                Ok(Ok(())) => {
                    if wait_for_sta_ip(sta_stack, Duration::from_secs(12)).await {
                        with_state(|state| {
                            state.runtime_mode = RuntimeNetworkMode::Client;
                            state.clear_clients();
                        });
                        Ok(RuntimeNetworkMode::Client)
                    } else {
                        println!("Client-Modus: Keine DHCP-IP erhalten, starte AP-Fallback");
                        apply_ap_settings(controller, settings).await?;
                        with_state(|state| {
                            state.runtime_mode = RuntimeNetworkMode::FallbackAccessPoint;
                            state.sta_connected = false;
                            state.sta_ip = None;
                        });
                        Ok(RuntimeNetworkMode::FallbackAccessPoint)
                    }
                }
                Ok(Err(err)) => {
                    println!("Client-Verbindung fehlgeschlagen, AP-Fallback wird gestartet: {:?}", err);
                    apply_ap_settings(controller, settings).await?;
                    with_state(|state| {
                        state.runtime_mode = RuntimeNetworkMode::FallbackAccessPoint;
                        state.sta_connected = false;
                        state.sta_ip = None;
                    });
                    Ok(RuntimeNetworkMode::FallbackAccessPoint)
                }
                Err(_) => {
                    println!("Client-Verbindung Timeout, AP-Fallback wird gestartet");
                    apply_ap_settings(controller, settings).await?;
                    with_state(|state| {
                        state.runtime_mode = RuntimeNetworkMode::FallbackAccessPoint;
                        state.sta_connected = false;
                        state.sta_ip = None;
                    });
                    Ok(RuntimeNetworkMode::FallbackAccessPoint)
                }
            }
        }
    }
}

async fn start_wifi_with_boot_fallback(
    controller: &mut WifiController<'static>,
    sta_stack: Stack<'static>,
    requested: ApSettings,
) -> ApSettings {
    match apply_wifi_settings_with_fallback(controller, sta_stack, &requested).await {
        Ok(_) => requested,
        Err(err) => {
            println!("WLAN-Start mit gespeicherter Konfiguration fehlgeschlagen: {:?}", err);

            let defaults = default_ap_settings();
            if requested != defaults {
                println!("Falle auf Standard-Konfiguration zurueck");
            }

            loop {
                match apply_wifi_settings_with_fallback(controller, sta_stack, &defaults).await {
                    Ok(_) => {
                        if let Err(save_err) = save_persisted_settings(&defaults) {
                            println!(
                                "Konnte Standard-Konfiguration nicht speichern: {save_err}"
                            );
                        } else {
                            println!("Standard-Konfiguration wiederhergestellt");
                        }
                        return defaults;
                    }
                    Err(default_err) => {
                        println!(
                            "WLAN-Start mit Standard-Konfiguration fehlgeschlagen: {:?}",
                            default_err
                        );
                        Timer::after(Duration::from_secs(1)).await;
                    }
                }
            }
        }
    }
}

async fn serve_http(stack: Stack<'static>) -> ! {
    loop {
        let mut rx_buffer = [0; 2048];
        let mut tx_buffer = [0; 4096];
        let mut socket = TcpSocket::new(stack, &mut rx_buffer, &mut tx_buffer);
        socket.set_timeout(Some(Duration::from_secs(10)));

        if let Err(err) = socket.accept(HTTP_PORT).await {
            println!("TCP accept Fehler: {:?}", err);
            Timer::after(Duration::from_millis(200)).await;
            continue;
        }

        let remote_ip = socket.remote_endpoint().map(|endpoint| endpoint.addr);
        let local_ip = stack.config_v4().map(|config| IpAddress::Ipv4(config.address.address()));
        let mut request_buffer = [0; 2048];
        let count = match socket.read(&mut request_buffer).await {
            Ok(0) => {
                socket.close();
                continue;
            }
            Ok(count) => {
                log_request(&request_buffer[..count]);
                count
            }
            Err(err) => {
                println!("TCP read Fehler: {:?}", err);
                socket.close();
                continue;
            }
        };

        let response = handle_request(&request_buffer[..count], remote_ip, local_ip);
        if let Err(err) =
            write_http_response(&mut socket, response.status_line, &response.body).await
        {
            println!("TCP write Fehler: {:?}", err);
        }

        let _ = socket.flush().await;
        socket.close();

        if let Some(settings) = response.apply_settings {
            Timer::after(Duration::from_millis(250)).await;
            CONFIG_SIGNAL.signal(settings);
        }
    }
}

struct HttpResponse {
    status_line: &'static str,
    body: String,
    apply_settings: Option<ApSettings>,
}

#[derive(Clone, Copy)]
enum RestartBehavior {
    AccessPointReconnect,
    ClientTransition,
}

struct HttpRequest<'a> {
    method: &'a str,
    path: &'a str,
    headers: &'a [u8],
    body: &'a [u8],
}

fn handle_request(
    request_bytes: &[u8],
    remote_ip: Option<IpAddress>,
    local_ip: Option<IpAddress>,
) -> HttpResponse {
    let request = match parse_http_request(request_bytes) {
        Some(request) => request,
        None => {
            let snapshot = snapshot_state();
            return render_page(
                "400 Bad Request",
                UiLanguage::De,
                remote_ip,
                local_ip,
                &snapshot,
                Some(localized_message(UiLanguage::De, LocalizedMessage::BadRequest)),
                None,
                None,
                None,
            );
        }
    };

    let language = detect_request_language(&request);
    let snapshot = snapshot_state();
    let current_settings = snapshot.settings.clone();
    let (route, _) = split_path_and_query(request.path);

    match (request.method, route) {
        ("GET", "/") => render_page(
            "200 OK",
            language,
            remote_ip,
            local_ip,
            &snapshot,
            None,
            None,
            None,
            None,
        ),
        ("POST", "/config") => match parse_settings_form(request.body, &current_settings) {
            Ok(settings) if settings == current_settings => render_page(
                "200 OK",
                language,
                remote_ip,
                local_ip,
                &snapshot,
                Some(localized_message(language, LocalizedMessage::NoChange)),
                None,
                None,
                None,
            ),
            Ok(settings) => render_page(
                "200 OK",
                language,
                remote_ip,
                local_ip,
                &snapshot,
                Some(localized_message(language, LocalizedMessage::Saved)),
                Some(&settings.clone()),
                Some(settings.clone()),
                Some(restart_behavior_for_settings(&settings)),
            ),
            Err(message) => render_page(
                "400 Bad Request",
                language,
                remote_ip,
                local_ip,
                &snapshot,
                Some(localize_form_error(language, message)),
                None,
                None,
                None,
            ),
        },
        ("POST", "/reset") => {
            let settings = default_ap_settings();
            if settings == current_settings {
                render_page(
                    "200 OK",
                    language,
                    remote_ip,
                    local_ip,
                    &snapshot,
                    Some(localized_message(language, LocalizedMessage::NoChange)),
                    None,
                    None,
                    None,
                )
            } else {
                render_page(
                    "200 OK",
                    language,
                    remote_ip,
                    local_ip,
                    &snapshot,
                    Some(localized_message(language, LocalizedMessage::Reset)),
                    Some(&settings.clone()),
                    Some(settings),
                    Some(RestartBehavior::AccessPointReconnect),
                )
            }
        }
        ("GET", "/favicon.ico") => HttpResponse {
            status_line: "204 No Content",
            body: String::new(),
            apply_settings: None,
        },
        _ => render_page(
            "404 Not Found",
            language,
            remote_ip,
            local_ip,
            &snapshot,
            Some(localized_message(language, LocalizedMessage::NotFound)),
            None,
            None,
            None,
        ),
    }
}

fn parse_http_request(buffer: &[u8]) -> Option<HttpRequest<'_>> {
    let header_end = find_bytes(buffer, b"\r\n\r\n")?;
    let head = &buffer[..header_end];
    let body = &buffer[header_end + 4..];

    let first_line_end = find_bytes(head, b"\r\n").unwrap_or(head.len());
    let first_line = core::str::from_utf8(&head[..first_line_end]).ok()?;
    let mut parts = first_line.split_whitespace();

    Some(HttpRequest {
        method: parts.next()?,
        path: parts.next()?,
        headers: if first_line_end + 2 <= head.len() {
            &head[first_line_end + 2..]
        } else {
            &[]
        },
        body,
    })
}

fn parse_settings_form(body: &[u8], current: &ApSettings) -> Result<ApSettings, SettingsFormError> {
    let ap_ssid_bytes = form_field(body, "ap_ssid").ok_or(SettingsFormError::MissingApSsid)?;
    let ap_password_bytes = form_field(body, "ap_password").unwrap_or_default();
    let sta_ssid_bytes = form_field(body, "sta_ssid").unwrap_or_default();
    let sta_password_bytes = form_field(body, "sta_password").unwrap_or_default();
    let mode_bytes = form_field(body, "wifi_mode").ok_or(SettingsFormError::InvalidMode)?;
    let led_enabled = form_field(body, "led_events").is_some();

    let ap_ssid =
        decode_form_component::<32>(ap_ssid_bytes).ok_or(SettingsFormError::InvalidApSsid)?;
    if ap_ssid.is_empty() {
        return Err(SettingsFormError::Settings(ApSettingsError::EmptyApSsid));
    }

    let ap_password_input = decode_form_component::<64>(ap_password_bytes)
        .ok_or(SettingsFormError::InvalidApPassword)?;
    let ap_password = if ap_password_input.is_empty() {
        current.ap_password.as_str()
    } else {
        ap_password_input.as_str()
    };

    let sta_ssid =
        decode_form_component::<32>(sta_ssid_bytes).ok_or(SettingsFormError::InvalidStaSsid)?;
    let sta_password_input = decode_form_component::<64>(sta_password_bytes)
        .ok_or(SettingsFormError::InvalidStaPassword)?;
    let wifi_mode = decode_form_component::<12>(mode_bytes)
        .and_then(|value| WifiModeSetting::from_code(value.as_str()))
        .ok_or(SettingsFormError::InvalidMode)?;

    let sta_password = if sta_ssid.is_empty() {
        ""
    } else if sta_password_input.is_empty() && sta_ssid == current.sta_ssid {
        current.sta_password.as_str()
    } else {
        sta_password_input.as_str()
    };

    ApSettings::new_full(
        ap_ssid.as_str(),
        ap_password,
        wifi_mode,
        sta_ssid.as_str(),
        sta_password,
        led_enabled,
    )
        .map_err(SettingsFormError::Settings)
}

fn form_field<'a>(body: &'a [u8], name: &str) -> Option<&'a [u8]> {
    let name = name.as_bytes();
    for pair in body.split(|byte| *byte == b'&') {
        let eq = pair.iter().position(|byte| *byte == b'=')?;
        if &pair[..eq] == name {
            return Some(&pair[eq + 1..]);
        }
    }
    None
}

fn decode_form_component<const N: usize>(input: &[u8]) -> Option<HString<N>> {
    let mut bytes = Vec::<u8, N>::new();
    let mut index = 0;

    while index < input.len() {
        let byte = match input[index] {
            b'+' => b' ',
            b'%' => {
                if index + 2 >= input.len() {
                    return None;
                }
                let hi = decode_hex(input[index + 1])?;
                let lo = decode_hex(input[index + 2])?;
                index += 2;
                (hi << 4) | lo
            }
            byte => byte,
        };

        bytes.push(byte).ok()?;
        index += 1;
    }

    let text = core::str::from_utf8(bytes.as_slice()).ok()?;
    let mut output = HString::<N>::new();
    output.push_str(text).ok()?;
    Some(output)
}

fn decode_hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

async fn write_http_response(
    socket: &mut TcpSocket<'_>,
    status_line: &str,
    body: &str,
) -> Result<(), embassy_net::tcp::Error> {
    let mut headers = String::new();
    let _ = write!(
        &mut headers,
        "HTTP/1.1 {status_line}\r\nContent-Type: text/html; charset=utf-8\r\nConnection: close\r\nCache-Control: no-store\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );

    socket.write_all(headers.as_bytes()).await?;
    socket.write_all(body.as_bytes()).await?;
    Ok(())
}

fn load_persisted_settings() -> Option<ApSettings> {
    // Erzwingt eine 4-Byte Ausrichtung im Speicher für den ESP32 ROM
    #[repr(C, align(4))]
    struct AlignedBuffer([u8; CONFIG_RECORD_SIZE]);

    let mut buffer = AlignedBuffer([0u8; CONFIG_RECORD_SIZE]);
    
    // Wir übergeben jetzt das ausgerichtete Array an die Flash-Funktion
    read_flash_aligned(CONFIG_PARTITION_OFFSET, &mut buffer.0).ok()?;
    decode_config_record(&buffer.0)
}

fn save_persisted_settings(settings: &ApSettings) -> Result<(), &'static str> {
    #[repr(C, align(4))]
    struct AlignedBuffer([u8; CONFIG_RECORD_SIZE]);

    let mut buffer = AlignedBuffer([0u8; CONFIG_RECORD_SIZE]);
    buffer.0.copy_from_slice(&encode_config_record(settings));

    // NEU: Der kritische Bereich!
    // Blockiert alle Interrupts (auch den Embassy-Timer), 
    // solange der Flash physisch bearbeitet wird.
    critical_section::with(|_| {
        unlock_flash()?;
        erase_flash_sector(CONFIG_PARTITION_OFFSET)?;
        write_flash_aligned(CONFIG_PARTITION_OFFSET, &buffer.0)?;
        Ok(())
    })
}

fn encode_config_record(settings: &ApSettings) -> [u8; CONFIG_RECORD_SIZE] {
    let mut raw = [0u8; CONFIG_RECORD_SIZE];
    raw[0..4].copy_from_slice(&CONFIG_RECORD_MAGIC.to_le_bytes());
    raw[4] = CONFIG_RECORD_VERSION;
    raw[5] = settings.ap_ssid.len() as u8;
    raw[6] = settings.ap_password.len() as u8;
    raw[7] = u8::from(settings.led_enabled);
    raw[12] = settings.wifi_mode as u8;
    raw[13] = settings.sta_ssid.len() as u8;
    raw[14] = settings.sta_password.len() as u8;
    raw[16..16 + settings.ap_ssid.len()].copy_from_slice(settings.ap_ssid.as_bytes());
    raw[48..48 + settings.ap_password.len()].copy_from_slice(settings.ap_password.as_bytes());
    raw[112..112 + settings.sta_ssid.len()].copy_from_slice(settings.sta_ssid.as_bytes());
    raw[144..144 + settings.sta_password.len()].copy_from_slice(settings.sta_password.as_bytes());
    let checksum = config_checksum(&raw);
    raw[8..12].copy_from_slice(&checksum.to_le_bytes());
    raw
}

fn decode_config_record(raw: &[u8; CONFIG_RECORD_SIZE]) -> Option<ApSettings> {
    if u32::from_le_bytes(raw[0..4].try_into().ok()?) != CONFIG_RECORD_MAGIC {
        return None;
    }
    if raw[4] != 1 && raw[4] != 2 && raw[4] != CONFIG_RECORD_VERSION {
        return None;
    }

    if raw[4] == CONFIG_RECORD_VERSION {
        if u32::from_le_bytes(raw[8..12].try_into().ok()?) != config_checksum(raw) {
            return None;
        }
    } else if u32::from_le_bytes(raw[8..12].try_into().ok()?) != config_checksum_legacy(raw) {
        return None;
    }

    if raw[4] == CONFIG_RECORD_VERSION {
        let ap_ssid_len = raw[5] as usize;
        let ap_password_len = raw[6] as usize;
        let sta_ssid_len = raw[13] as usize;
        let sta_password_len = raw[14] as usize;
        if ap_ssid_len == 0 || ap_ssid_len > 32 || !(8..=63).contains(&ap_password_len) {
            return None;
        }
        if sta_ssid_len > 32 || sta_password_len > 64 {
            return None;
        }

        let wifi_mode = match raw[12] {
            0 => WifiModeSetting::Auto,
            1 => WifiModeSetting::ApOnly,
            2 => WifiModeSetting::Client,
            _ => return None,
        };
        let ap_ssid = core::str::from_utf8(&raw[16..16 + ap_ssid_len]).ok()?;
        let ap_password = core::str::from_utf8(&raw[48..48 + ap_password_len]).ok()?;
        let sta_ssid = core::str::from_utf8(&raw[112..112 + sta_ssid_len]).ok()?;
        let sta_password = core::str::from_utf8(&raw[144..144 + sta_password_len]).ok()?;
        let led_enabled = raw[7] != 0;
        return ApSettings::new_full(
            ap_ssid,
            ap_password,
            wifi_mode,
            sta_ssid,
            sta_password,
            led_enabled,
        )
        .ok();
    }

    let ssid_len = raw[5] as usize;
    let password_len = raw[6] as usize;
    if ssid_len == 0 || ssid_len > 32 || !(8..=63).contains(&password_len) {
        return None;
    }

    let ssid = core::str::from_utf8(&raw[12..12 + ssid_len]).ok()?;
    let password = core::str::from_utf8(&raw[44..44 + password_len]).ok()?;
    let led_enabled = if raw[4] == 1 { true } else { raw[7] != 0 };
    ApSettings::new_full(ssid, password, WifiModeSetting::ApOnly, "", "", led_enabled).ok()
}

fn config_checksum(raw: &[u8; CONFIG_RECORD_SIZE]) -> u32 {
    let mut hash = 0x811C_9DC5u32;
    for (index, byte) in raw.iter().enumerate() {
        if (8..12).contains(&index) {
            continue;
        }
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}

fn config_checksum_legacy(raw: &[u8; CONFIG_RECORD_SIZE]) -> u32 {
    let mut hash = 0x811C_9DC5u32;
    for (index, byte) in raw.iter().take(CONFIG_RECORD_LEGACY_SIZE).enumerate() {
        if (8..12).contains(&index) {
            continue;
        }
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}

fn unlock_flash() -> Result<(), &'static str> {
    let result = unsafe { esp_rom_spiflash_unlock() };
    if result == ESP_ROM_SPIFLASH_RESULT_OK {
        Ok(())
    } else {
        Err("Flash konnte nicht entsperrt werden.")
    }
}

fn erase_flash_sector(address: u32) -> Result<(), &'static str> {
    if address % CONFIG_FLASH_SECTOR_SIZE != 0 {
        return Err("Flash-Sektoradresse ist nicht ausgerichtet.");
    }

    let result = unsafe { esp_rom_spiflash_erase_sector(address / CONFIG_FLASH_SECTOR_SIZE) };
    if result == ESP_ROM_SPIFLASH_RESULT_OK {
        Ok(())
    } else {
        Err("Flash-Sektor konnte nicht geloescht werden.")
    }
}

fn read_flash_aligned(address: u32, buffer: &mut [u8]) -> Result<(), &'static str> {
    if address % 4 != 0 || buffer.len() % 4 != 0 {
        return Err("Flash-Read ist nicht 4-Byte-ausgerichtet.");
    }

    let result = unsafe {
        esp_rom_spiflash_read(
            address,
            buffer.as_mut_ptr().cast::<u32>().cast_const(),
            buffer.len() as u32,
        )
    };
    if result == ESP_ROM_SPIFLASH_RESULT_OK {
        Ok(())
    } else {
        Err("Flash konnte nicht gelesen werden.")
    }
}

fn write_flash_aligned(address: u32, buffer: &[u8]) -> Result<(), &'static str> {
    if address % 4 != 0 || buffer.len() % 4 != 0 {
        return Err("Flash-Write ist nicht 4-Byte-ausgerichtet.");
    }

    let result = unsafe {
        esp_rom_spiflash_write(address, buffer.as_ptr().cast::<u32>(), buffer.len() as u32)
    };
    if result == ESP_ROM_SPIFLASH_RESULT_OK {
        Ok(())
    } else {
        Err("Flash konnte nicht geschrieben werden.")
    }
}

#[derive(Clone, Copy)]
enum LocalizedMessage {
    BadRequest,
    NoChange,
    Saved,
    Reset,
    NotFound,
}

fn render_page(
    status_line: &'static str,
    language: UiLanguage,
    remote_ip: Option<IpAddress>,
    local_ip: Option<IpAddress>,
    snapshot: &AppSnapshot,
    message: Option<&str>,
    form_settings: Option<&ApSettings>,
    apply_settings: Option<ApSettings>,
    restart_behavior: Option<RestartBehavior>,
) -> HttpResponse {
    let text = ui_text(language);
    let display_settings = form_settings.unwrap_or(&snapshot.settings);
    let requester = remote_ip
        .map(format_ip)
        .unwrap_or_else(|| String::from(text.unknown_ip));
    let device_ip = local_ip
        .map(format_ip)
        .unwrap_or_else(|| String::from(text.unknown_ip));
    let ap_ip = if snapshot.ap_active {
        format_ip(IpAddress::Ipv4(ipv4_from(AP_IP)))
    } else {
        String::from(text.disabled)
    };
    let sta_ip = snapshot
        .sta_ip
        .map(|value| format_ip(IpAddress::Ipv4(value)))
        .unwrap_or_else(|| String::from(text.no_lease));
    let home_ssid = if display_settings.sta_ssid.is_empty() {
        String::from(text.not_configured)
    } else {
        html_escape(display_settings.sta_ssid.as_str())
    };

    let mut body = String::new();
    body.push_str("<!doctype html><html lang=\"");
    body.push_str(language.code());
    body.push_str(
        "\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
         <title>M5StickC Plus2</title>\
         <style>\
         :root{color-scheme:light;background:#f5f1e8;color:#1f252b;font-family:\"Trebuchet MS\",Verdana,sans-serif;}\
         body{margin:0;background:linear-gradient(160deg,#efe4cf,#d5e5e6 62%,#b8c6d6);min-height:100vh;}\
         main{max-width:920px;margin:0 auto;padding:28px 18px 48px;}\
         h1{font-size:2.2rem;margin:0 0 10px;color:#12324a;}\
         p{line-height:1.5;}\
         .grid{display:grid;gap:16px;grid-template-columns:repeat(auto-fit,minmax(260px,1fr));}\
         .card{background:rgba(255,255,255,0.84);backdrop-filter:blur(6px);border:1px solid rgba(18,50,74,0.14);border-radius:18px;padding:18px;box-shadow:0 12px 28px rgba(18,50,74,0.10);}\
         .hero{margin-bottom:18px;}\
         .topbar{display:flex;justify-content:space-between;gap:12px;align-items:flex-start;flex-wrap:wrap;}\
         .badge{display:inline-block;padding:6px 10px;border-radius:999px;background:#12324a;color:#fff;font-size:0.85rem;letter-spacing:0.04em;text-transform:uppercase;}\
         .lang-switch{display:flex;gap:8px;}\
         .lang-switch a{text-decoration:none;padding:6px 10px;border-radius:999px;border:1px solid rgba(18,50,74,0.18);color:#12324a;background:rgba(255,255,255,0.75);font-size:0.85rem;font-weight:700;}\
         .msg{margin:14px 0 0;padding:12px 14px;border-radius:12px;background:#e9f4ff;border:1px solid #89afd0;}\
         .stat{font-size:1.4rem;font-weight:700;color:#12324a;margin:4px 0 0;}\
         dl{margin:0;}dt{font-size:0.8rem;text-transform:uppercase;letter-spacing:0.05em;color:#5b6c79;}dd{margin:4px 0 14px;font-size:1.05rem;font-weight:600;}\
         table{width:100%;border-collapse:collapse;margin-top:10px;}th,td{text-align:left;padding:10px 8px;border-bottom:1px solid rgba(18,50,74,0.12);font-size:0.95rem;}\
         th{font-size:0.8rem;text-transform:uppercase;letter-spacing:0.05em;color:#5b6c79;}\
         .pill{display:inline-block;padding:4px 10px;border-radius:999px;font-size:0.8rem;font-weight:700;}\
         .online{background:#daf4df;color:#14532d;}.offline{background:#f1e3cf;color:#8a4a10;}\
         form{display:grid;gap:14px;}label{display:grid;gap:6px;font-weight:700;color:#12324a;}\
         select,input{width:100%;box-sizing:border-box;padding:12px 14px;border-radius:12px;border:1px solid #9ab0c2;background:#fff;font:inherit;}\
         .toggle{display:flex;gap:10px;align-items:center;font-weight:700;color:#12324a;}\
         .toggle input{width:auto;padding:0;accent-color:#12324a;}\
         small{color:#5b6c79;}button{border:0;border-radius:14px;padding:12px 16px;background:#c24d2c;color:#fff;font:inherit;font-weight:700;cursor:pointer;}\
         button:hover{background:#a64024;}\
         @media (max-width:600px){main{padding:20px 14px 40px;}h1{font-size:1.8rem;}}\
         </style></head><body><main>",
    );
    body.push_str("<section class=\"hero card\">");
    let _ = write!(
        &mut body,
        "<div class=\"topbar\"><div><span class=\"badge\">{}</span><h1>M5StickC Plus2</h1></div>\
         <nav class=\"lang-switch\"><a href=\"/?lang=de\">{}</a><a href=\"/?lang=en\">{}</a></nav></div>",
        text.title_badge,
        text.lang_de,
        text.lang_en,
    );
    let _ = write!(&mut body, "<p>{}</p>", text.intro);
    if let Some(message) = message {
        let _ = write!(&mut body, "<div class=\"msg\">{}</div>", html_escape(message));
    }
    body.push_str("</section>");

    body.push_str("<section class=\"grid\">");
    let _ = write!(
        &mut body,
        "<article class=\"card\"><h2>{}</h2>\
         <dl>\
         <dt>{}</dt><dd>{}</dd>\
         <dt>{}</dt><dd>{}</dd>\
         <dt>{}</dt><dd>{}</dd>\
         <dt>{}</dt><dd>{}</dd>\
         <dt>{}</dt><dd>{}</dd>\
         <dt>{}</dt><dd>{}</dd>\
         <dt>{}</dt><dd>{}</dd>\
         <dt>{}</dt><dd>{}</dd>\
         <dt>{}</dt><dd>{}</dd>\
         <dt>{}</dt><dd>{}</dd>\
         </dl></article>",
        text.section_network,
        text.device_ip,
        html_escape(&device_ip),
        text.ap_ip,
        html_escape(&ap_ip),
        text.sta_ip,
        html_escape(&sta_ip),
        text.client_ip,
        html_escape(&requester),
        text.active_ssid,
        html_escape(display_settings.ap_ssid.as_str()),
        text.home_ssid,
        home_ssid,
        text.wifi_mode,
        wifi_mode_label(language, display_settings.wifi_mode),
        text.runtime_mode,
        runtime_mode_label(language, snapshot.runtime_mode),
        text.upstream_status,
        if snapshot.sta_connected {
            text.online
        } else {
            text.disconnected
        },
        text.led_status,
        if display_settings.led_enabled {
            text.enabled
        } else {
            text.disabled
        },
    );

    let connected = snapshot
        .clients
        .iter()
        .filter_map(Option::as_ref)
        .filter(|entry| entry.connected)
        .count();
    let known = snapshot.clients.iter().filter(|entry| entry.is_some()).count();
    let _ = write!(
        &mut body,
        "<article class=\"card\"><h2>{}</h2>\
         <div class=\"stat\">{connected}</div>\
         <p>{}</p>\
         <dl>\
         <dt>{}</dt><dd>{known}</dd>\
         <dt>{}</dt><dd>192.168.4.{} - 192.168.4.{}</dd>\
         <dt>{}</dt><dd>{}</dd>\
         </dl></article>",
        text.section_clients,
        text.connected_devices,
        text.known_entries,
        text.dhcp_range,
        DHCP_POOL_START,
        DHCP_POOL_START.saturating_add(DHCP_POOL_SIZE).saturating_sub(1),
        text.security,
        "WPA2-Personal",
    );
    body.push_str("</section>");

    body.push_str("<section class=\"grid\">");
    let _ = write!(
        &mut body,
        "<article class=\"card\"><h2>{}</h2>",
        text.section_connected_clients,
    );
    let mut rows = 0usize;
    let _ = write!(
        &mut body,
        "<table><thead><tr><th>{}</th><th>{}</th><th>{}</th></tr></thead><tbody>",
        text.status,
        text.mac,
        text.ip,
    );
    for entry in snapshot.clients.iter().filter_map(Option::as_ref) {
        rows += 1;
        let status_class = if entry.connected { "online" } else { "offline" };
        let status_text = if entry.connected {
            text.online
        } else {
            text.offline
        };
        let _ = write!(
            &mut body,
            "<tr><td><span class=\"pill {status_class}\">{status_text}</span></td><td>{}</td><td>{}</td></tr>",
            html_escape(&format_mac(entry.mac)),
            html_escape(&format_ip_opt(entry.ip, language)),
        );
    }
    if rows == 0 {
        let _ = write!(&mut body, "<tr><td colspan=\"3\">{}</td></tr>", text.no_clients);
    }
    body.push_str("</tbody></table></article>");

    let _ = write!(
        &mut body,
        "<article class=\"card\"><h2>{}</h2>\
         <form method=\"post\" action=\"/config\">\
         <input type=\"hidden\" name=\"lang\" value=\"{}\">\
         <label>{}\
         <select name=\"wifi_mode\">\
         <option value=\"auto\"{}>{}</option>\
         <option value=\"ap\"{}>{}</option>\
         <option value=\"client\"{}>{}</option>\
         </select>\
         </label>\
         <label>{}\
         <input name=\"ap_ssid\" maxlength=\"32\" value=\"{}\" required>\
         </label>\
         <label>{}\
         <input type=\"password\" name=\"ap_password\" minlength=\"8\" maxlength=\"63\" placeholder=\"{}\">\
         </label>\
         <label>{}\
         <input name=\"sta_ssid\" maxlength=\"32\" value=\"{}\">\
         </label>\
         <label>{}\
         <input type=\"password\" name=\"sta_password\" maxlength=\"63\" placeholder=\"{}\">\
         </label>\
         <label class=\"toggle\"><input type=\"checkbox\" name=\"led_events\"{}>{}</label>\
         <small>{}. {}</small>\
         <small>{}</small>\
         <button type=\"submit\">{}</button>\
         </form>\
         <hr style=\"border:none;border-top:1px solid rgba(18,50,74,0.12);margin:18px 0;\">\
         <h3 style=\"margin:0 0 8px;color:#12324a;\">{}</h3>\
         <p style=\"margin:0 0 14px;\">{}</p>\
         <form method=\"post\" action=\"/reset\">\
         <input type=\"hidden\" name=\"lang\" value=\"{}\">\
         <button type=\"submit\">{}</button>\
         </form></article>",
        text.section_ap_credentials,
        language.code(),
        text.wifi_mode,
        if display_settings.wifi_mode == WifiModeSetting::Auto {
            " selected"
        } else {
            ""
        },
        text.wifi_mode_auto,
        if display_settings.wifi_mode == WifiModeSetting::ApOnly {
            " selected"
        } else {
            ""
        },
        text.wifi_mode_ap_only,
        if display_settings.wifi_mode == WifiModeSetting::Client {
            " selected"
        } else {
            ""
        },
        text.wifi_mode_client,
        text.ap_ssid_label,
        html_escape(display_settings.ap_ssid.as_str()),
        text.ap_password_label,
        text.ap_password_placeholder,
        text.sta_ssid_label,
        html_escape(display_settings.sta_ssid.as_str()),
        text.sta_password_label,
        text.sta_password_placeholder,
        if display_settings.led_enabled {
            " checked"
        } else {
            ""
        },
        text.led_toggle_label,
        if apply_settings.is_some() {
            text.config_pending
        } else {
            text.config_current
        },
        text.message_saved,
        text.led_toggle_help,
        text.save_button,
        text.reset_title,
        text.reset_help,
        language.code(),
        text.reset_button,
    );

    if let Some(restart_behavior) = restart_behavior {
        match restart_behavior {
            RestartBehavior::AccessPointReconnect => {
                let _ = write!(
                    &mut body,
                    "<article class=\"card\"><h2>{}</h2><p>{}</p><p id=\"reconnect-countdown\">{}</p><p id=\"reconnect-status\"></p></article>",
                    text.config_pending,
                    text.restart_wait,
                    text.restart_countdown,
                );
                let _ = write!(
                    &mut body,
                    "<script>\
                     (function(){{\
                     const target='http://192.168.4.1/?lang={}';\
                     const countdown=document.getElementById('reconnect-countdown');\
                     const status=document.getElementById('reconnect-status');\
                     let remaining=4;\
                     let tries=0;\
                     function probe(){{\
                     tries+=1;\
                     if(status){{status.textContent='{} ('+tries+')';}}\
                     fetch(target,{{cache:'no-store',mode:'no-cors'}})\
                     .then(function(){{window.location.replace(target);}})\
                     .catch(function(){{setTimeout(probe,1500);}});\
                     }}\
                     function tick(){{\
                     if(countdown){{countdown.textContent='{} '+remaining+'...';}}\
                     if(remaining<=0){{probe();return;}}\
                     remaining-=1;\
                     setTimeout(tick,1000);\
                     }}\
                     tick();\
                     }})();\
                     </script>",
                    language.code(),
                    text.restart_retry,
                    text.restart_countdown,
                );
            }
            RestartBehavior::ClientTransition => {
                let _ = write!(
                    &mut body,
                    "<article class=\"card\"><h2>{}</h2><p>{}</p><p>{}</p></article>",
                    text.config_pending,
                    text.restart_wait,
                    text.restart_client_hint,
                );
            }
        }
    }

    body.push_str("</section></main></body></html>");

    HttpResponse {
        status_line,
        body,
        apply_settings,
    }
}

fn snapshot_state() -> AppSnapshot {
    with_state(|state| AppSnapshot {
        settings: state.settings.clone(),
        clients: state.clients,
        runtime_mode: state.runtime_mode,
        ap_active: state.ap_active,
        sta_connected: state.sta_connected,
        sta_ip: state.sta_ip,
    })
}

fn restart_behavior_for_settings(settings: &ApSettings) -> RestartBehavior {
    match settings.wifi_mode {
        WifiModeSetting::ApOnly | WifiModeSetting::Auto => RestartBehavior::AccessPointReconnect,
        WifiModeSetting::Client => {
            if settings.has_sta_credentials() {
                RestartBehavior::ClientTransition
            } else {
                RestartBehavior::AccessPointReconnect
            }
        }
    }
}

fn wifi_mode_label(language: UiLanguage, mode: WifiModeSetting) -> &'static str {
    let text = ui_text(language);
    match mode {
        WifiModeSetting::Auto => text.wifi_mode_auto,
        WifiModeSetting::ApOnly => text.wifi_mode_ap_only,
        WifiModeSetting::Client => text.wifi_mode_client,
    }
}

fn runtime_mode_label(language: UiLanguage, mode: RuntimeNetworkMode) -> &'static str {
    let text = ui_text(language);
    match mode {
        RuntimeNetworkMode::Booting => text.runtime_booting,
        RuntimeNetworkMode::AccessPoint => text.runtime_ap,
        RuntimeNetworkMode::Client => text.runtime_client,
        RuntimeNetworkMode::FallbackAccessPoint => text.runtime_fallback_ap,
    }
}

fn with_state<R>(f: impl FnOnce(&mut AppState) -> R) -> R {
    APP_STATE.lock(|state| {
        let mut borrowed = state.borrow_mut();
        f(&mut borrowed)
    })
}

fn format_ip_opt(ip: Option<Ipv4Address>, language: UiLanguage) -> String {
    ip.map(|value| format_ip(IpAddress::Ipv4(value)))
        .unwrap_or_else(|| String::from(ui_text(language).no_lease))
}

fn format_ip(ip: IpAddress) -> String {
    let mut text = String::new();
    let _ = write!(&mut text, "{ip}");
    text
}

fn format_mac(mac: [u8; 6]) -> String {
    let mut text = String::new();
    let _ = write!(
        &mut text,
        "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
        mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]
    );
    text
}

fn html_escape(input: &str) -> String {
    let mut escaped = String::new();
    for ch in input.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            _ => escaped.push(ch),
        }
    }
    escaped
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }

    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn split_path_and_query(path: &str) -> (&str, Option<&str>) {
    if let Some((route, query)) = path.split_once('?') {
        (route, Some(query))
    } else {
        (path, None)
    }
}

fn query_param<'a>(query: &'a str, name: &str) -> Option<&'a str> {
    for pair in query.split('&') {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        if key == name {
            return Some(value);
        }
    }
    None
}

fn header_value<'a>(headers: &'a [u8], name: &str) -> Option<&'a str> {
    let headers = core::str::from_utf8(headers).ok()?;
    for line in headers.split("\r\n") {
        let (header_name, value) = line.split_once(':')?;
        if header_name.eq_ignore_ascii_case(name) {
            return Some(value.trim());
        }
    }
    None
}

fn detect_request_language(request: &HttpRequest<'_>) -> UiLanguage {
    let (_, query) = split_path_and_query(request.path);
    if let Some(lang) = query.and_then(|query| query_param(query, "lang")) {
        if let Some(language) = UiLanguage::from_code(lang) {
            return language;
        }
    }

    if let Some(lang) = form_field(request.body, "lang")
        .and_then(|value| decode_form_component::<8>(value))
        .and_then(|value| UiLanguage::from_code(value.as_str()))
    {
        return lang;
    }

    if let Some(header) = header_value(request.headers, "Accept-Language") {
        for part in header.split(',') {
            let code = part.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
            if let Some(language) = UiLanguage::from_code(code.as_str()) {
                return language;
            }
            if let Some((base, _)) = code.split_once('-') {
                if let Some(language) = UiLanguage::from_code(base) {
                    return language;
                }
            }
        }
    }

    UiLanguage::De
}

fn localized_message(language: UiLanguage, message: LocalizedMessage) -> &'static str {
    let text = ui_text(language);
    match message {
        LocalizedMessage::BadRequest => text.message_bad_request,
        LocalizedMessage::NoChange => text.message_no_change,
        LocalizedMessage::Saved => text.message_saved,
        LocalizedMessage::Reset => text.message_reset,
        LocalizedMessage::NotFound => text.message_not_found,
    }
}

fn localize_form_error(language: UiLanguage, error: SettingsFormError) -> &'static str {
    match (language, error) {
        (UiLanguage::De, SettingsFormError::MissingApSsid) => "Die AP-SSID fehlt.",
        (UiLanguage::En, SettingsFormError::MissingApSsid) => "The AP SSID is missing.",
        (UiLanguage::De, SettingsFormError::InvalidApSsid) => "Die AP-SSID ist ungueltig.",
        (UiLanguage::En, SettingsFormError::InvalidApSsid) => "The AP SSID is invalid.",
        (UiLanguage::De, SettingsFormError::InvalidApPassword) => {
            "Das AP-Passwort ist ungueltig."
        }
        (UiLanguage::En, SettingsFormError::InvalidApPassword) => {
            "The AP password is invalid."
        }
        (UiLanguage::De, SettingsFormError::InvalidStaSsid) => {
            "Die Heim-WLAN-SSID ist ungueltig."
        }
        (UiLanguage::En, SettingsFormError::InvalidStaSsid) => {
            "The home Wi-Fi SSID is invalid."
        }
        (UiLanguage::De, SettingsFormError::InvalidStaPassword) => {
            "Das Heim-WLAN-Passwort ist ungueltig."
        }
        (UiLanguage::En, SettingsFormError::InvalidStaPassword) => {
            "The home Wi-Fi password is invalid."
        }
        (UiLanguage::De, SettingsFormError::InvalidMode) => "Der WLAN-Modus ist ungueltig.",
        (UiLanguage::En, SettingsFormError::InvalidMode) => "The Wi-Fi mode is invalid.",
        (UiLanguage::De, SettingsFormError::Settings(ApSettingsError::EmptyApSsid)) => {
            "Die AP-SSID darf nicht leer sein."
        }
        (UiLanguage::En, SettingsFormError::Settings(ApSettingsError::EmptyApSsid)) => {
            "The AP SSID must not be empty."
        }
        (UiLanguage::De, SettingsFormError::Settings(ApSettingsError::ApSsidTooLong)) => {
            "Die AP-SSID darf hoechstens 32 Zeichen haben."
        }
        (UiLanguage::En, SettingsFormError::Settings(ApSettingsError::ApSsidTooLong)) => {
            "The AP SSID must be at most 32 characters long."
        }
        (UiLanguage::De, SettingsFormError::Settings(ApSettingsError::ApPasswordLength)) => {
            "AP-Passwoerter muessen 8 bis 63 Zeichen lang sein."
        }
        (UiLanguage::En, SettingsFormError::Settings(ApSettingsError::ApPasswordLength)) => {
            "AP passwords must be between 8 and 63 characters."
        }
        (UiLanguage::De, SettingsFormError::Settings(ApSettingsError::StaSsidTooLong)) => {
            "Die Heim-WLAN-SSID darf hoechstens 32 Zeichen haben."
        }
        (UiLanguage::En, SettingsFormError::Settings(ApSettingsError::StaSsidTooLong)) => {
            "The home Wi-Fi SSID must be at most 32 characters long."
        }
        (UiLanguage::De, SettingsFormError::Settings(ApSettingsError::StaPasswordLength)) => {
            "Heim-WLAN-Passwoerter muessen leer oder 8 bis 63 Zeichen lang sein."
        }
        (UiLanguage::En, SettingsFormError::Settings(ApSettingsError::StaPasswordLength)) => {
            "Home Wi-Fi passwords must be empty or 8 to 63 characters long."
        }
        (UiLanguage::De, SettingsFormError::Settings(ApSettingsError::StoreApSsid)) => {
            "Die AP-SSID konnte nicht gespeichert werden."
        }
        (UiLanguage::En, SettingsFormError::Settings(ApSettingsError::StoreApSsid)) => {
            "The AP SSID could not be stored."
        }
        (UiLanguage::De, SettingsFormError::Settings(ApSettingsError::StoreApPassword)) => {
            "Das AP-Passwort konnte nicht gespeichert werden."
        }
        (UiLanguage::En, SettingsFormError::Settings(ApSettingsError::StoreApPassword)) => {
            "The AP password could not be stored."
        }
        (UiLanguage::De, SettingsFormError::Settings(ApSettingsError::StoreStaSsid)) => {
            "Die Heim-WLAN-SSID konnte nicht gespeichert werden."
        }
        (UiLanguage::En, SettingsFormError::Settings(ApSettingsError::StoreStaSsid)) => {
            "The home Wi-Fi SSID could not be stored."
        }
        (UiLanguage::De, SettingsFormError::Settings(ApSettingsError::StoreStaPassword)) => {
            "Das Heim-WLAN-Passwort konnte nicht gespeichert werden."
        }
        (UiLanguage::En, SettingsFormError::Settings(ApSettingsError::StoreStaPassword)) => {
            "The home Wi-Fi password could not be stored."
        }
    }
}

fn ui_text(language: UiLanguage) -> UiText {
    match language {
        UiLanguage::De => UiText {
            title_badge: "SoftAP Dashboard",
            intro: "Diese Seite zeigt Setup-AP, Client-Modus und die aktuellen Netzwerkdaten des Geraets. Du kannst hier zwischen AP-only, Auto und Client wechseln und ein Heim-WLAN hinterlegen.",
            section_network: "Netzwerk",
            section_clients: "Clients",
            section_connected_clients: "Verbundene Clients",
            section_ap_credentials: "WLAN konfigurieren",
            ap_ip: "AP-IP",
            device_ip: "Geraete-IP",
            sta_ip: "Client-IP",
            client_ip: "Deine Client-IP",
            active_ssid: "SSID aktiv",
            home_ssid: "Heim-WLAN",
            security: "Sicherheit",
            wifi_mode: "WLAN-Modus",
            runtime_mode: "Aktiver Modus",
            upstream_status: "Uplink-Status",
            connected_devices: "Aktiv verbundene Geraete",
            known_entries: "Bekannte Eintraege",
            dhcp_range: "DHCP-Bereich",
            status: "Status",
            mac: "MAC",
            ip: "IP",
            no_clients: "Noch keine Clients verbunden.",
            ap_ssid_label: "Setup-AP SSID",
            ap_password_label: "Setup-AP Passwort",
            ap_password_placeholder: "leer lassen = unveraendert",
            sta_ssid_label: "Heim-WLAN SSID",
            sta_password_label: "Heim-WLAN Passwort",
            sta_password_placeholder: "leer lassen = bisheriges Passwort oder offenes WLAN",
            wifi_mode_auto: "Auto",
            wifi_mode_ap_only: "AP only",
            wifi_mode_client: "Client",
            led_toggle_label: "Status-LED bei Ereignissen aktivieren",
            led_toggle_help: "Kurzer LED-Impuls bei neuer Client-Verbindung und nach erfolgreichem Speichern.",
            reset_title: "Werkseinstellungen",
            reset_help: "Setzt SSID, Passwort und LED-Einstellung auf die Standardwerte zurueck.",
            reset_button: "Auf Werkseinstellungen zuruecksetzen",
            config_current: "Aktuelle Konfiguration",
            config_pending: "Neue Konfiguration wird angewendet",
            save_button: "Speichern und Geraet neu starten",
            online: "online",
            offline: "offline",
            enabled: "aktiv",
            disabled: "deaktiviert",
            unknown_ip: "unbekannt",
            no_lease: "noch keine Lease",
            not_configured: "nicht konfiguriert",
            disconnected: "getrennt",
            runtime_booting: "Startet",
            runtime_ap: "Access Point",
            runtime_client: "Client",
            runtime_fallback_ap: "Fallback-AP",
            lang_de: "Deutsch",
            lang_en: "English",
            message_bad_request: "Die HTTP-Anfrage konnte nicht gelesen werden.",
            message_no_change: "Keine Aenderung erkannt.",
            message_saved: "Einstellungen gespeichert. Das Geraet startet gleich neu.",
            message_reset: "Werkseinstellungen wiederhergestellt. Das Geraet startet gleich neu.",
            message_not_found: "Die angeforderte Seite wurde nicht gefunden.",
            led_status: "Status-LED",
            restart_wait: "Das Geraet wird neu gestartet. Die Verbindung trennt sich kurz.",
            restart_countdown: "Erster Verbindungsversuch in",
            restart_retry: "Warte auf die Rueckkehr des Access Points",
            restart_client_hint: "Wenn der Client-Modus erfolgreich verbindet, oeffne die UI ueber die neue Geraete-IP aus deinem Router oder verbinde dich bei Fehlschlag wieder mit dem Setup-AP unter 192.168.4.1.",
        },
        UiLanguage::En => UiText {
            title_badge: "SoftAP Dashboard",
            intro: "This page shows the setup AP, client mode status, and the current network details of the device. You can switch between AP only, Auto, and Client mode and store one home Wi-Fi network.",
            section_network: "Network",
            section_clients: "Clients",
            section_connected_clients: "Connected Clients",
            section_ap_credentials: "Configure Wi-Fi",
            ap_ip: "AP IP",
            device_ip: "Device IP",
            sta_ip: "Client IP",
            client_ip: "Your Client IP",
            active_ssid: "Active SSID",
            home_ssid: "Home Wi-Fi",
            security: "Security",
            wifi_mode: "Wi-Fi Mode",
            runtime_mode: "Active Mode",
            upstream_status: "Uplink Status",
            connected_devices: "Currently connected devices",
            known_entries: "Known entries",
            dhcp_range: "DHCP range",
            status: "Status",
            mac: "MAC",
            ip: "IP",
            no_clients: "No clients connected yet.",
            ap_ssid_label: "Setup AP SSID",
            ap_password_label: "Setup AP Password",
            ap_password_placeholder: "leave empty to keep the current password",
            sta_ssid_label: "Home Wi-Fi SSID",
            sta_password_label: "Home Wi-Fi Password",
            sta_password_placeholder: "leave empty to keep the current password or use an open network",
            wifi_mode_auto: "Auto",
            wifi_mode_ap_only: "AP only",
            wifi_mode_client: "Client",
            led_toggle_label: "Enable status LED events",
            led_toggle_help: "Short LED pulse on new client connection and after a successful settings save.",
            reset_title: "Factory Defaults",
            reset_help: "Restores the default SSID, password, and LED setting.",
            reset_button: "Restore factory defaults",
            config_current: "Current configuration",
            config_pending: "New configuration will be applied",
            save_button: "Save and restart device",
            online: "online",
            offline: "offline",
            enabled: "enabled",
            disabled: "disabled",
            unknown_ip: "unknown",
            no_lease: "no lease yet",
            not_configured: "not configured",
            disconnected: "disconnected",
            runtime_booting: "Booting",
            runtime_ap: "Access Point",
            runtime_client: "Client",
            runtime_fallback_ap: "Fallback AP",
            lang_de: "Deutsch",
            lang_en: "English",
            message_bad_request: "The HTTP request could not be parsed.",
            message_no_change: "No change detected.",
            message_saved: "Settings saved. The device will restart in a moment.",
            message_reset: "Factory defaults restored. The device will restart in a moment.",
            message_not_found: "The requested page was not found.",
            led_status: "Status LED",
            restart_wait: "The device is restarting. Connectivity will briefly drop.",
            restart_countdown: "First reconnect attempt in",
            restart_retry: "Waiting for the access point to come back",
            restart_client_hint: "If client mode connects successfully, reopen the UI on the device IP assigned by your router. If that fails, reconnect to the setup AP at 192.168.4.1.",
        },
    }
}

fn log_request(request: &[u8]) {
    let line_end = find_bytes(request, b"\r\n").unwrap_or(request.len());
    if let Ok(line) = core::str::from_utf8(&request[..line_end]) {
        println!("HTTP {line}");
    }
}

struct DhcpReply<'a> {
    bytes: &'a [u8],
    endpoint: IpEndpoint,
    client_mac: [u8; 6],
    client_ip: Ipv4Address,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DhcpMessageType {
    Discover = 1,
    Offer = 2,
    Request = 3,
    Ack = 5,
}

struct DhcpRequest {
    xid: [u8; 4],
    flags: u16,
    client_mac: [u8; 6],
    ciaddr: Ipv4Address,
    requested_ip: Option<Ipv4Address>,
    message_type: DhcpMessageType,
}

#[derive(Default)]
struct ParsedDhcpOptions {
    requested_ip: Option<Ipv4Address>,
    message_type: Option<DhcpMessageType>,
}

fn build_dhcp_response<'a>(request: &[u8], output: &'a mut [u8]) -> Option<DhcpReply<'a>> {
    let request = parse_dhcp_request(request)?;
    let requested_ip = request
        .requested_ip
        .filter(|ip| is_lease_ip(*ip))
        .or_else(|| {
            if request.ciaddr != ipv4_from([0, 0, 0, 0]) && is_lease_ip(request.ciaddr) {
                Some(request.ciaddr)
            } else {
                None
            }
        });
    let client_ip = requested_ip.unwrap_or_else(|| select_client_ip(request.client_mac));
    let reply_type = match request.message_type {
        DhcpMessageType::Discover => DhcpMessageType::Offer,
        DhcpMessageType::Request => DhcpMessageType::Ack,
        _ => return None,
    };
    let endpoint_ip = if request.flags & DHCP_FLAG_BROADCAST != 0
        || request.ciaddr == ipv4_from([0, 0, 0, 0])
    {
        IpAddress::Ipv4(ipv4_from([255, 255, 255, 255]))
    } else {
        IpAddress::Ipv4(client_ip)
    };
    let len = encode_dhcp_reply(output, &request, client_ip, reply_type)?;

    Some(DhcpReply {
        bytes: &output[..len],
        endpoint: IpEndpoint::new(endpoint_ip, DHCP_CLIENT_PORT),
        client_mac: request.client_mac,
        client_ip,
    })
}

fn parse_dhcp_request(packet: &[u8]) -> Option<DhcpRequest> {
    if packet.len() < DHCP_MIN_PACKET_LEN {
        return None;
    }
    if packet[DHCP_FIELD_OP] != DHCP_OP_REQUEST
        || packet[DHCP_FIELD_HTYPE] != DHCP_HTYPE_ETHERNET
        || packet[DHCP_FIELD_HLEN] != DHCP_HLEN_ETHERNET
    {
        return None;
    }
    if u32::from_be_bytes(packet[DHCP_FIELD_MAGIC].try_into().ok()?) != DHCP_MAGIC_NUMBER {
        return None;
    }

    let options = parse_dhcp_options(&packet[DHCP_OPTIONS_OFFSET..])?;
    let message_type = options.message_type?;

    Some(DhcpRequest {
        xid: packet[DHCP_FIELD_XID].try_into().ok()?,
        flags: u16::from_be_bytes(packet[DHCP_FIELD_FLAGS].try_into().ok()?),
        client_mac: packet[DHCP_FIELD_CHADDR].try_into().ok()?,
        ciaddr: ipv4_from_slice(&packet[DHCP_FIELD_CIADDR])?,
        requested_ip: options.requested_ip,
        message_type,
    })
}

fn parse_dhcp_options(options: &[u8]) -> Option<ParsedDhcpOptions> {
    let mut parsed = ParsedDhcpOptions::default();
    let mut index = 0usize;

    while index < options.len() {
        let option = options[index];
        index += 1;

        match option {
            0 => continue,
            DHCP_OPT_END => break,
            _ => {}
        }

        if index >= options.len() {
            return None;
        }
        let len = options[index] as usize;
        index += 1;
        if index + len > options.len() {
            return None;
        }
        let value = &options[index..index + len];
        index += len;

        match option {
            DHCP_OPT_MESSAGE_TYPE if len == 1 => {
                parsed.message_type = match value[0] {
                    1 => Some(DhcpMessageType::Discover),
                    3 => Some(DhcpMessageType::Request),
                    _ => None,
                };
            }
            DHCP_OPT_REQUESTED_IP if len == 4 => {
                parsed.requested_ip = ipv4_from_slice(value);
            }
            _ => {}
        }
    }

    Some(parsed)
}

fn select_client_ip(mac: [u8; 6]) -> Ipv4Address {
    if let Some(existing) = with_state(|state| {
        state
            .clients
            .iter()
            .filter_map(Option::as_ref)
            .find(|entry| entry.mac == mac)
            .and_then(|entry| entry.ip)
            .filter(|ip| is_lease_ip(*ip))
    }) {
        return existing;
    }

    let preferred = mac[5] % DHCP_POOL_SIZE;
    for offset in 0..DHCP_POOL_SIZE {
        let host = DHCP_POOL_START + ((preferred + offset) % DHCP_POOL_SIZE);
        let candidate = ipv4_from([AP_IP[0], AP_IP[1], AP_IP[2], host]);
        let taken = with_state(|state| {
            state
                .clients
                .iter()
                .filter_map(Option::as_ref)
                .filter(|entry| entry.mac != mac)
                .any(|entry| entry.ip == Some(candidate))
        });
        if !taken {
            return candidate;
        }
    }

    ipv4_from([AP_IP[0], AP_IP[1], AP_IP[2], DHCP_POOL_START])
}

fn is_lease_ip(ip: Ipv4Address) -> bool {
    let octets = ip.octets();
    octets[0] == AP_IP[0]
        && octets[1] == AP_IP[1]
        && octets[2] == AP_IP[2]
        && octets[3] >= DHCP_POOL_START
        && octets[3] < DHCP_POOL_START.saturating_add(DHCP_POOL_SIZE)
}

fn encode_dhcp_reply(
    output: &mut [u8],
    request: &DhcpRequest,
    client_ip: Ipv4Address,
    message_type: DhcpMessageType,
) -> Option<usize> {
    if output.len() < 300 {
        return None;
    }

    output.fill(0);
    output[DHCP_FIELD_OP] = DHCP_OP_REPLY;
    output[DHCP_FIELD_HTYPE] = DHCP_HTYPE_ETHERNET;
    output[DHCP_FIELD_HLEN] = DHCP_HLEN_ETHERNET;
    output[DHCP_FIELD_XID].copy_from_slice(&request.xid);
    output[DHCP_FIELD_FLAGS].copy_from_slice(&request.flags.to_be_bytes());
    output[DHCP_FIELD_YIADDR].copy_from_slice(&client_ip.octets());
    output[DHCP_FIELD_SIADDR].copy_from_slice(&AP_IP);
    output[DHCP_FIELD_CHADDR].copy_from_slice(&request.client_mac);
    output[DHCP_FIELD_MAGIC].copy_from_slice(&DHCP_MAGIC_NUMBER.to_be_bytes());

    let mut index = DHCP_OPTIONS_OFFSET;
    write_option(output, &mut index, DHCP_OPT_MESSAGE_TYPE, &[message_type as u8])?;
    write_option(output, &mut index, DHCP_OPT_SERVER_IDENTIFIER, &AP_IP)?;
    write_option(output, &mut index, DHCP_OPT_SUBNET_MASK, &AP_NETMASK)?;
    write_option(output, &mut index, DHCP_OPT_ROUTER, &AP_IP)?;
    write_option(output, &mut index, DHCP_OPT_DNS_SERVER, &AP_IP)?;
    write_option(output, &mut index, DHCP_OPT_BROADCAST_ADDRESS, &AP_BROADCAST)?;
    write_option(
        output,
        &mut index,
        DHCP_OPT_IP_LEASE_TIME,
        &DHCP_LEASE_TIME_SECS.to_be_bytes(),
    )?;
    write_option(
        output,
        &mut index,
        DHCP_OPT_RENEWAL_TIME,
        &DHCP_RENEWAL_TIME_SECS.to_be_bytes(),
    )?;
    write_option(
        output,
        &mut index,
        DHCP_OPT_REBINDING_TIME,
        &DHCP_REBIND_TIME_SECS.to_be_bytes(),
    )?;

    if index >= output.len() {
        return None;
    }
    output[index] = DHCP_OPT_END;
    index += 1;

    while index < 300 {
        output[index] = 0;
        index += 1;
    }

    Some(index)
}

fn write_option(output: &mut [u8], index: &mut usize, code: u8, value: &[u8]) -> Option<()> {
    let end = *index + 2 + value.len();
    if end > output.len() || value.len() > u8::MAX as usize {
        return None;
    }

    output[*index] = code;
    output[*index + 1] = value.len() as u8;
    output[*index + 2..end].copy_from_slice(value);
    *index = end;
    Some(())
}

fn ipv4_from(bytes: [u8; 4]) -> Ipv4Address {
    Ipv4Address::new(bytes[0], bytes[1], bytes[2], bytes[3])
}

fn ipv4_from_slice(bytes: &[u8]) -> Option<Ipv4Address> {
    Some(ipv4_from(bytes.try_into().ok()?))
}
