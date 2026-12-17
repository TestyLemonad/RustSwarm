use std::time::Instant;
use tokio::sync::mpsc;

#[derive(Clone, Debug)]
pub enum Command {
    Connect { address: String, version: String, count: usize },
    Attack { nickname: String },
    Stop,
    Mode(String),
    Chat(String),
    Quit,
}

#[derive(Clone, Debug)]
pub struct BotRow {
    pub name: String,
    pub status: String,
    pub hp: String,
    pub ping: String,
    pub coords: String,
    pub action: String,
}

#[derive(Clone, Debug)]
pub struct LogLine { pub text: String, pub kind: LogKind }
#[derive(Clone, Copy, Debug)]
pub enum LogKind { System, Chat, Error }

pub struct AppState {
    pub bots: Vec<BotRow>,
    pub logs: Vec<LogLine>,
    pub address: String,
    pub version: String,
    pub target: Option<String>,
    pub mode: String,
    pub started: Instant,
    pub quit: bool,
    pub scroll: u16,
    pub follow: bool,
    pub pending_chat: Vec<String>,
}
impl Default for AppState {
    fn default() -> Self {
        Self { bots: Vec::new(), logs: vec![LogLine { text: "[RustSwarm] Dashboard ready. Authorized test environments only.".into(), kind: LogKind::System }], address: "not connected".into(), version: "auto".into(), target: None, mode: "1.9".into(), started: Instant::now(), quit: false, scroll: 0, follow: true, pending_chat: Vec::new() }
    }
}
impl AppState {
    pub fn log(&mut self, text: impl Into<String>, kind: LogKind) {
        self.logs.push(LogLine { text: text.into(), kind });
        if self.logs.len() > 1500 { self.logs.drain(..500); }
        if self.follow { self.scroll = self.logs.len().saturating_sub(1).min(u16::MAX as usize) as u16; }
    }
}

pub fn parse_command(raw: &str) -> Result<Option<Command>, String> {
    let mut words = raw.trim().split_whitespace();
    let Some(cmd) = words.next() else { return Ok(None) };
    match cmd {
        "/connect" => {
            let address = words.next().ok_or("Usage: /connect <ip:port> <version> <count>")?;
            let version = words.next().ok_or("Usage: /connect <ip:port> <version> <count>")?;
            let count: usize = words.next().ok_or("Usage: /connect <ip:port> <version> <count>")?.parse().map_err(|_| "count must be a number")?;
            if words.next().is_some() || count == 0 || count > 100 { return Err("Use 1–100 clients in an authorized test environment".into()); }
            Ok(Some(Command::Connect { address: address.into(), version: version.into(), count }))
        }
        "/attack" => { let nickname = words.next().ok_or("Usage: /attack <nickname>")?; if words.next().is_some() { return Err("Usage: /attack <nickname>".into()); } Ok(Some(Command::Attack { nickname: nickname.into() })) },
        "/stop" => Ok(Some(Command::Stop)),
        "/mode" => { let m = words.next().ok_or("Usage: /mode <1.8 | 1.9>")?; if !["1.8", "1.9"].contains(&m) { return Err("Mode must be 1.8 or 1.9".into()); } Ok(Some(Command::Mode(m.into()))) }
        "/chat" => { let message = raw.trim().strip_prefix("/chat").unwrap_or("").trim(); if message.is_empty() { return Err("Usage: /chat <message>".into()); } Ok(Some(Command::Chat(message.into()))) }
        "/quit" => Ok(Some(Command::Quit)),
        _ => Err("Unknown command. Try /connect, /stop, /mode, /chat, /quit".into()),
    }
}

pub async fn submit(tx: &mpsc::Sender<Command>, state: &tokio::sync::RwLock<AppState>, raw: &str) {
    match parse_command(raw) {
        Ok(Some(command)) => { if tx.send(command).await.is_err() { state.write().await.log("[RustSwarm] Worker unavailable", LogKind::Error); } }
        Ok(None) => {}
        Err(error) => state.write().await.log(format!("[RustSwarm] {error}"), LogKind::Error),
    }
}
