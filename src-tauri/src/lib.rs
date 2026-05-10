use std::io::{Read, Write};
use std::sync::{Mutex, mpsc};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use serde::Serialize;
use tauri::{AppHandle, Emitter, State};

// ── protocol helpers ──────────────────────────────────────────────────────────

fn xor_checksum(bytes: &[u8]) -> u8 {
    bytes.iter().fold(0u8, |acc, &b| acc ^ b)
}

fn build_read_weight(id: u8) -> [u8; 5] {
    let p = [0xFE_u8, 0x7F, id, 0x82];
    [p[0], p[1], p[2], p[3], xor_checksum(&p)]
}

fn build_read_param(id: u8, opcode: u8) -> [u8; 5] {
    let p = [0xFE_u8, 0x7F, id, opcode];
    [p[0], p[1], p[2], p[3], xor_checksum(&p)]
}

fn build_write_cmd(id: u8, opcode: u8, d0: u8, d1: u8, d2: u8) -> [u8; 8] {
    let p = [0xFE_u8, 0x7F, id, opcode, d0, d1, d2];
    let chk = xor_checksum(&p);
    [p[0], p[1], p[2], p[3], p[4], p[5], p[6], chk]
}

fn bytes_to_hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{:02X}", x)).collect::<Vec<_>>().join(" ")
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

// ── event payloads ────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize)]
pub struct SerialReply {
    pub ts_ms: u64,
    pub id: u8,
    pub opcode: u8,
    pub value: u32,
    pub extra: u8,
    pub hex: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DebugFrame {
    pub ts_ms: u64,
    pub dir: String,
    pub hex: String,
}

// ── poll thread ───────────────────────────────────────────────────────────────

enum PortCmd {
    WriteAndRead(Vec<u8>),
    UpdateIds(Vec<u8>),
    Stop,
}

/// Send `bytes`, read 8-byte reply. Emits serial-frame for TX/RX and
/// serial-reply on any valid 55 AA response.
fn transact(port: &mut Box<dyn serialport::SerialPort>, bytes: &[u8], app: &AppHandle) {
    let tx_hex = bytes_to_hex(bytes);
    if port.write_all(bytes).is_err() {
        return;
    }
    app.emit("serial-frame", DebugFrame { ts_ms: now_ms(), dir: "TX".into(), hex: tx_hex }).ok();

    let mut buf = [0u8; 8];
    match port.read_exact(&mut buf) {
        Ok(()) => {
            let rx_hex = bytes_to_hex(&buf);
            app.emit("serial-frame", DebugFrame { ts_ms: now_ms(), dir: "RX".into(), hex: rx_hex.clone() }).ok();
            if buf[0] == 0x55 && buf[1] == 0xAA {
                app.emit("serial-reply", SerialReply {
                    ts_ms: now_ms(),
                    id: buf[2],
                    opcode: buf[3],
                    value: (buf[4] as u32) | ((buf[5] as u32) << 8),
                    extra: buf[6],
                    hex: rx_hex,
                }).ok();
            }
        }
        Err(_) => {} // timeout — device silent, skip
    }
}

fn poll_loop(
    port_name: String,
    mut scale_ids: Vec<u8>,
    rx: mpsc::Receiver<PortCmd>,
    app: AppHandle,
) {
    let mut port = match serialport::new(&port_name, 38400)
        .data_bits(serialport::DataBits::Eight)
        .parity(serialport::Parity::None)
        .stop_bits(serialport::StopBits::One)
        .flow_control(serialport::FlowControl::None)
        .timeout(Duration::from_millis(150))
        .open()
    {
        Ok(p) => p,
        Err(e) => {
            app.emit("serial-error", format!("Cannot open {port_name}: {e}")).ok();
            return;
        }
    };

    app.emit("serial-connected", port_name).ok();

    'outer: loop {
        // Drain queued commands before each poll cycle
        loop {
            match rx.try_recv() {
                Ok(PortCmd::WriteAndRead(bytes)) => {
                    transact(&mut port, &bytes, &app);
                    thread::sleep(Duration::from_millis(30));
                }
                Ok(PortCmd::UpdateIds(ids)) => { scale_ids = ids; }
                Ok(PortCmd::Stop) => break 'outer,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => break 'outer,
            }
        }

        // Snapshot IDs so UpdateIds can mutate scale_ids freely during the cycle
        let cycle_ids = scale_ids.clone();
        for &id in &cycle_ids {
            match rx.try_recv() {
                Ok(PortCmd::WriteAndRead(bytes)) => {
                    transact(&mut port, &bytes, &app);
                    thread::sleep(Duration::from_millis(30));
                }
                Ok(PortCmd::UpdateIds(ids)) => { scale_ids = ids; }
                Ok(PortCmd::Stop) => break 'outer,
                Err(_) => {}
            }
            transact(&mut port, &build_read_weight(id), &app);
            thread::sleep(Duration::from_millis(50));
        }

        thread::sleep(Duration::from_millis(250));
    }

    app.emit("serial-disconnected", ()).ok();
}

// ── app state ─────────────────────────────────────────────────────────────────

pub struct AppState {
    port_tx: Mutex<Option<mpsc::Sender<PortCmd>>>,
}

impl Default for AppState {
    fn default() -> Self {
        Self { port_tx: Mutex::new(None) }
    }
}

fn queue(bytes: Vec<u8>, state: &AppState) -> Result<(), String> {
    match state.port_tx.lock().unwrap().as_ref() {
        Some(tx) => tx.send(PortCmd::WriteAndRead(bytes)).map_err(|e| e.to_string()),
        None => Err("Not connected".into()),
    }
}

// ── tauri commands ────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize)]
pub struct PortInfo {
    pub name: String,
    pub is_usb: bool,
}

#[tauri::command]
fn list_ports() -> Vec<PortInfo> {
    let mut ports: Vec<PortInfo> = serialport::available_ports()
        .unwrap_or_default()
        .into_iter()
        .filter(|p| !matches!(p.port_type, serialport::SerialPortType::BluetoothPort))
        .map(|p| PortInfo {
            is_usb: matches!(p.port_type, serialport::SerialPortType::UsbPort(_)),
            name: p.port_name,
        })
        .collect();
    // USB ports first so the frontend can auto-select the most likely candidate
    ports.sort_by_key(|p| !p.is_usb);
    ports
}

#[tauri::command]
fn connect(
    port_name: String,
    scale_ids: Vec<u8>,
    state: State<'_, AppState>,
    app: AppHandle,
) -> Result<(), String> {
    let mut guard = state.port_tx.lock().unwrap();
    // Stop any existing poll thread before starting a new one
    if let Some(old_tx) = guard.take() {
        old_tx.send(PortCmd::Stop).ok();
        // Release the lock while we wait for the old thread to close the port
        drop(guard);
        thread::sleep(Duration::from_millis(150));
        guard = state.port_tx.lock().unwrap();
    }
    let (tx, rx) = mpsc::channel::<PortCmd>();
    *guard = Some(tx);
    thread::spawn(move || poll_loop(port_name, scale_ids, rx, app));
    Ok(())
}

#[tauri::command]
fn disconnect(state: State<'_, AppState>) -> Result<(), String> {
    if let Some(tx) = state.port_tx.lock().unwrap().take() {
        tx.send(PortCmd::Stop).ok();
    }
    Ok(())
}

#[tauri::command]
fn send_zero(id: u8, state: State<'_, AppState>) -> Result<(), String> {
    queue(build_write_cmd(id, 0x03, 0x01, 0x01, 0x01).to_vec(), &state)
}

#[tauri::command]
fn send_cal_zero(id: u8, state: State<'_, AppState>) -> Result<(), String> {
    // Scale ignores Cal Zero sent in isolation — it requires the calibration read
    // sequence first (confirmed live: isolated send echoes but applies nothing).
    queue(build_read_weight(id).to_vec(), &state)?;
    for &op in &[0x8Du8, 0x85, 0x84, 0x8C, 0x81] {
        queue(build_read_param(id, op).to_vec(), &state)?;
    }
    queue(build_write_cmd(id, 0x04, 0x01, 0x01, 0x01).to_vec(), &state)
}

#[tauri::command]
fn set_filter(id: u8, value: u8, state: State<'_, AppState>) -> Result<(), String> {
    queue(build_write_cmd(id, 0x10, value, 0x01, 0x01).to_vec(), &state)
}

#[tauri::command]
fn set_increment(id: u8, combo_index: u8, state: State<'_, AppState>) -> Result<(), String> {
    queue(build_write_cmd(id, 0x09, combo_index, 0x01, 0x01).to_vec(), &state)
}

#[tauri::command]
fn set_max(id: u8, value: u32, state: State<'_, AppState>) -> Result<(), String> {
    let d = value.to_le_bytes();
    queue(build_write_cmd(id, 0x08, d[0], d[1], d[2]).to_vec(), &state)
}

#[tauri::command]
fn set_load(id: u8, value: u32, state: State<'_, AppState>) -> Result<(), String> {
    let d = value.to_le_bytes();
    queue(build_write_cmd(id, 0x0B, d[0], d[1], d[2]).to_vec(), &state)
}

#[tauri::command]
fn set_address(old_addr: u8, new_addr: u8, state: State<'_, AppState>) -> Result<(), String> {
    queue(build_write_cmd(old_addr, 0x06, new_addr, new_addr, new_addr).to_vec(), &state)
}

#[tauri::command]
fn update_scale_ids(ids: Vec<u8>, state: State<'_, AppState>) -> Result<(), String> {
    match state.port_tx.lock().unwrap().as_ref() {
        Some(tx) => tx.send(PortCmd::UpdateIds(ids)).map_err(|e| e.to_string()),
        None => Err("Not connected".into()),
    }
}

#[tauri::command]
fn read_params(id: u8, state: State<'_, AppState>) -> Result<(), String> {
    // Calibration read sequence: filter(8D), max(84), increment(85), address(81), version(8C)
    for &op in &[0x8Du8, 0x84, 0x85, 0x81, 0x8C] {
        queue(build_read_param(id, op).to_vec(), &state)?;
    }
    Ok(())
}

// ── entry point ───────────────────────────────────────────────────────────────

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .manage(AppState::default())
        .invoke_handler(tauri::generate_handler![
            list_ports,
            connect,
            disconnect,
            update_scale_ids,
            send_zero,
            send_cal_zero,
            set_filter,
            set_increment,
            set_max,
            set_load,
            set_address,
            read_params,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
