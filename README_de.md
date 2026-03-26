# m5stickc-plus2-wifi-control

[![Rust](https://img.shields.io/badge/Rust-no__std-orange.svg)](https://www.rust-lang.org/)
[![Hardware](https://img.shields.io/badge/Hardware-M5StickC%20Plus2-blue.svg)](https://m5stack.com/products/m5stickc-plus2)
[![License](https://img.shields.io/badge/License-MIT%20OR%20Apache--2.0-green.svg)](#license)

*(🇬🇧 [Read this in English](README.md))*

Eine hochgradig optimierte, asynchrone `no_std` Rust-Firmware für den **M5StickC Plus2** (ESP32-PICO-V3-02). Dieses Projekt verwandelt das Gerät in eine eigenständige Wi-Fi-Appliance mit einem integrierten Web-Dashboard zur einfachen Netzwerkkonfiguration.

![Dashboard Screenshot](docs/screenshot_de.png)

## ✨ Features

* **Vollständig Asynchron (`embassy`)**: Parallele Verarbeitung von Webserver, DHCP-Server und WLAN-Management ohne blockierende Delays.
* **Smart Auto/Mixed-Mode**: 
  * Der ESP32 kann nicht gleichzeitig auf zwei verschiedenen WLAN-Kanälen funken. Diese Firmware **scannt dynamisch** den Kanal des Ziel-Netzwerks (z. B. deines Heim-WLANs) und zieht den eigenen Setup-Access-Point automatisch auf diesen Kanal um. Das garantiert eine extrem stabile Verbindung!
* **Integriertes Web-Dashboard**: Ein schlankes, zweisprachiges (Deutsch/Englisch) Web-Interface, ausgeliefert direkt aus dem ESP32-Speicher.
* **Robuste Persistenz**: Einstellungen überleben jeden Neustart. Durch 4-Byte Memory Alignment und `critical_section` Sperren wird der Flash-Speicher extrem sicher beschrieben, ohne Core-Panics auszulösen.
* **Integrierter DHCP-Server**: Weist verbundenen Clients im AP-Modus automatisch IP-Adressen zu (`192.168.4.20` - `.199`).
* **Hardware-Integration**: Steuerung des Power-Hold-Pins (damit das Gerät eingeschaltet bleibt) und optisches Feedback über die rote Status-LED.

## 🛠 Voraussetzungen

Da es sich um ein echtes Bare-Metal Rust-Projekt handelt, benötigst du die ESP-Rust-Toolchain:

1. **Rust installieren:** [rustup.rs](https://rustup.rs/)
2. **ESP-Toolchain installieren:**
   ```bash
   cargo install espup
   espup install
   ```
   *(Unter Windows:* `.%USERPROFILE%\export-esp.ps1` *ausführen, unter Linux/macOS:* `. ~/export-esp.sh`*)*
3. **Flasher installieren:**
   ```bash
   cargo install espflash
   ```

## 🚀 Kompilieren und Flashen

Schließe deinen M5StickC Plus2 per USB an und führe im Projektverzeichnis folgenden Befehl aus:

```bash
# Baut das Projekt im Release-Modus und flasht es auf das Gerät.
# Der --monitor Parameter öffnet direkt danach die serielle Konsole für Logs.
cargo build --release
espflash flash --monitor
```

> **Wichtig:** Das Projekt verwendet eine eigene Partitionstabelle (`partitions.csv`), um einen dedizierten Bereich für die WLAN-Konfiguration (`0x7F0000`) zu reservieren. Das Tool `espflash` erkennt und verwendet diese automatisch.

## 📖 Bedienung

Nach dem ersten Flashen (oder nach einem Werksreset) startet das Gerät im **Access-Point-Modus**.

1. Verbinde dich mit dem WLAN des M5Sticks:
   * **SSID:** `M5StickCPlus2`
   * **Passwort:** `M5StickC2!`
2. Öffne einen Browser und rufe das Dashboard auf:
   * **URL:** `http://192.168.4.1`
3. Gib im Dashboard die Zugangsdaten deines Heim-WLANs ein, wähle den Modus "Auto" und klicke auf Speichern.
4. Der M5Stick trennt die Verbindung sicher, speichert die Daten in den Flash-Speicher und startet neu.
5. Anschließend verbindet er sich mit deinem Heim-WLAN und hostet das Dashboard unter der IP-Adresse, die ihm dein Router (z. B. FritzBox) zugewiesen hat.

### Die Netzwerk-Modi
* **Access Point (AP):** Das Gerät spannt nur sein eigenes Netzwerk auf.
* **Client (Station):** Das Gerät verbindet sich nur mit deinem Heim-WLAN. (Achtung: Wenn das WLAN nicht erreichbar ist, musst du das Gerät ggf. neu flashen, da der Einrichtungs-AP fehlt).
* **Auto (Mixed):** Der empfohlene Modus! Das Gerät verbindet sich mit dem Heim-WLAN und spannt parallel den Einrichtungs-AP auf. Falls das Heim-WLAN nicht erreichbar ist, fällt es auf reinen AP-Betrieb zurück.

## 🏗 Technische Highlights im Code

* **Flash Memory Alignment:** Die `load_persisted_settings` und `save_persisted_settings` Funktionen nutzen `#[repr(C, align(4))]`, um die strengen Hardware-Anforderungen des ESP32-ROMs für SPI-Flash-Operationen zu erfüllen.
* **Interrupt-Sicherheit:** Das Löschen von Flash-Sektoren geschieht innerhalb einer `critical_section::with(|_| { ... })`. Das verhindert, dass `embassy`-Hardware-Timer während des Schreibvorgangs feuern und den Chip zum Absturz bringen.

## 📝 Lizenz

Dieses Projekt ist doppelt lizenziert unter wahlweise:
* **MIT-Lizenz** ([LICENSE-MIT](LICENSE-MIT))
* **Apache-Lizenz, Version 2.0** ([LICENSE-APACHE](LICENSE-APACHE))
