# m5stickc-plus2-wifi-control

[![Rust](https://img.shields.io/badge/Rust-no__std-orange.svg)](https://www.rust-lang.org/)
[![Hardware](https://img.shields.io/badge/Hardware-M5StickC%20Plus2-blue.svg)](https://m5stack.com/products/m5stickc-plus2)
[![License](https://img.shields.io/badge/License-MIT%20OR%20Apache--2.0-green.svg)](#license)

*(🇩🇪 [Lies dies auf Deutsch](README_de.md))*

A highly optimized, asynchronous `no_std` Rust firmware for the **M5StickC Plus2** (ESP32-PICO-V3-02). This project turns the device into a standalone Wi-Fi appliance with an integrated web dashboard for easy network configuration.

![Dashboard Screenshot](docs/screenshot.png)

## ✨ Features

* **Fully Asynchronous (`embassy`)**: Parallel processing of the web server, DHCP server, and Wi-Fi management without blocking delays.
* **Smart Auto/Mixed-Mode**: 
  * The ESP32 cannot transmit on two different Wi-Fi channels simultaneously. This firmware **dynamically scans** the target network's channel (e.g., your home Wi-Fi) and automatically moves its own setup Access Point to this channel. This guarantees an extremely stable connection!
* **Integrated Web Dashboard**: A sleek, bilingual (English/German) web interface served directly from the ESP32 memory.
* **Robust Persistence**: Settings survive every reboot. Through 4-byte memory alignment and `critical_section` locks, the flash memory is written to extremely safely without triggering core panics.
* **Integrated DHCP Server**: Automatically assigns IP addresses to connected clients in AP mode (`192.168.4.20` - `.199`).
* **Hardware Integration**: Controls the power-hold pin (to keep the device turned on) and provides visual feedback via the red status LED.

## 🛠 Prerequisites

Since this is a true bare-metal Rust project, you will need the ESP Rust toolchain:

1. **Install Rust:** [rustup.rs](https://rustup.rs/)
2. **Install ESP Toolchain:**
   ```bash
   cargo install espup
   espup install
   ```
   *(On Windows run:* `.%USERPROFILE%\export-esp.ps1`*, on Linux/macOS run:* `. ~/export-esp.sh`*)*
3. **Install Flasher:**
   ```bash
   cargo install espflash
   ```

## 🚀 Compiling and Flashing

Connect your M5StickC Plus2 via USB and run the following command in the project directory:

```bash
# Builds the project in release mode and flashes it to the device.
# The --monitor parameter opens the serial console for logs immediately after.
cargo build --release
espflash flash --monitor
```

> **Important:** The project uses a custom partition table (`partitions.csv`) to reserve a dedicated area for the Wi-Fi configuration (`0x7F0000`). The `espflash` tool automatically detects and applies this.

## 📖 Usage

After the first flash (or after a factory reset), the device boots in **Access Point Mode**.

1. Connect to the Wi-Fi network of the M5Stick:
   * **SSID:** `M5StickCPlus2`
   * **Password:** `M5StickC2!`
2. Open a browser and navigate to the dashboard:
   * **URL:** `http://192.168.4.1`
3. Enter the credentials of your home Wi-Fi in the dashboard, select the "Auto" mode, and click Save.
4. The M5Stick safely disconnects, saves the data to the flash memory, and restarts.
5. It will then connect to your home Wi-Fi and host the dashboard under the IP address assigned by your router.

### Network Modes
* **Access Point (AP):** The device only hosts its own network.
* **Client (Station):** The device only connects to your home Wi-Fi. (Warning: If the Wi-Fi is unreachable, you might need to re-flash the device as the setup AP will be missing).
* **Auto (Mixed):** The recommended mode! The device connects to the home Wi-Fi and simultaneously hosts the setup AP. If the home Wi-Fi is unreachable, it falls back to pure AP mode.

## 🏗 Technical Highlights

* **Flash Memory Alignment:** The `load_persisted_settings` and `save_persisted_settings` functions use `#[repr(C, align(4))]` to meet the strict hardware requirements of the ESP32 ROM for SPI flash operations.
* **Interrupt Safety:** Flash sectors are erased within a `critical_section::with(|_| { ... })`. This prevents `embassy` hardware timers from firing during the write process and crashing the chip.

## 📝 License

This project is dual-licensed under either:
* **MIT License** ([LICENSE-MIT](LICENSE-MIT))
* **Apache License, Version 2.0** ([LICENSE-APACHE](LICENSE-APACHE))
