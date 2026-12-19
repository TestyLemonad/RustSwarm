use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeSet, HashMap, VecDeque},
    fs,
    io,
    sync::{Arc, Mutex},
    time::Instant,
};

pub const CONFIG_FILE: &str = "config.json";

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CombatMode {
    #[default]
    Cooldown,
    ClickSpam,
}

impl CombatMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Cooldown => "Режим 1.9+ · По кулдауну",
            Self::ClickSpam => "Режим 1.8 · Спам кликами",
        }
    }
}

/// The high-level behavior of the whole swarm. This is deliberately separate
/// from [`CombatMode`], which only selects the combat rules used in attack
/// mode.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SwarmMode {
    #[default]
    Attack,
    Wait,
    SearchGear,
}

impl SwarmMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Attack => "Атака",
            Self::Wait => "Ожидание",
            Self::SearchGear => "Поиск снаряжения",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Attack => "Следовать за целью и атаковать её.",
            Self::Wait => "Остановить движение, атаки и лут.",
            Self::SearchGear => "Искать и лутать снаряжение, затем оптимизировать войско.",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub address: String,
    pub version: String,
    pub bot_count: usize,
    pub join_delay_ms: u64,
    pub mode: CombatMode,
    pub swarm_mode: SwarmMode,
    pub cps: u8,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            address: "localhost:25565".into(),
            version: "1.21.4".into(),
            bot_count: 1,
            join_delay_ms: 1000,
            mode: CombatMode::Cooldown,
            swarm_mode: SwarmMode::Attack,
            cps: 10,
        }
    }
}

impl AppSettings {
    /// Read settings from `config.json`; missing or malformed settings fall back to defaults.
    pub fn load() -> (Self, Option<String>) {
        let contents = match fs::read_to_string(CONFIG_FILE) {
            Ok(contents) => contents,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return (Self::default(), None);
            }
            Err(error) => {
                return (
                    Self::default(),
                    Some(format!("Не удалось прочитать {CONFIG_FILE}: {error}")),
                );
            }
        };

        match serde_json::from_str::<Self>(&contents) {
            Ok(settings) => (settings.sanitized(), None),
            Err(error) => (
                Self::default(),
                Some(format!("Не удалось разобрать {CONFIG_FILE}: {error}")),
            ),
        }
    }

    pub fn save(&self) -> Result<(), String> {
        let contents = serde_json::to_string_pretty(self)
            .map_err(|error| format!("Не удалось сериализовать настройки: {error}"))?;
        fs::write(CONFIG_FILE, contents)
            .map_err(|error| format!("Не удалось сохранить {CONFIG_FILE}: {error}"))
    }

    pub fn sanitized(mut self) -> Self {
        self.address = if self.address.trim().is_empty() {
            Self::default().address
        } else {
            self.address.trim().to_owned()
        };
        self.version = if self.version.trim().is_empty() {
            Self::default().version
        } else {
            self.version.trim().to_owned()
        };
        self.bot_count = self.bot_count.clamp(1, 50);
        self.join_delay_ms = self.join_delay_ms.min(60_000);
        self.cps = self.cps.clamp(6, 16);
        self
    }
}

#[derive(Clone, Debug)]
pub enum Command {
    Connect {
        address: String,
        version: String,
        count: usize,
        join_delay_ms: u64,
    },
    Disconnect,
    Attack { nickname: String },
    Stop,
    Mode(CombatMode),
    SwarmMode(SwarmMode),
    Cps(u8),
    Chat(ChatMessage),
    JumpAll,
    ToggleSneak,
    Quit,
}

#[derive(Clone, Debug)]
pub struct ChatMessage {
    pub text: String,
    /// `None` means send from every connected bot.
    pub bot: Option<String>,
}

#[derive(Clone, Debug)]
pub enum SwarmAction {
    Jump,
    Crouch(bool),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BotStatus {
    Connecting,
    Online,
    Dead,
    Offline,
}

impl BotStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Connecting => "Подключение",
            Self::Online => "В сети",
            Self::Dead => "Погиб",
            Self::Offline => "Отключен",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BotAction {
    Waiting,
    Moving,
    Interacting,
    Searching,
    Looting,
    Trading,
}

impl BotAction {
    pub fn label(self) -> &'static str {
        match self {
            Self::Waiting => "Ожидание",
            Self::Moving => "Движение к цели",
            Self::Interacting => "Взаимодействие",
            Self::Searching => "Поиск снаряжения",
            Self::Looting => "Лут",
            Self::Trading => "Обмен снаряжением",
        }
    }
}

#[derive(Clone, Debug)]
pub struct BotRow {
    pub name: String,
    pub status: BotStatus,
    pub hp: f32,
    pub coords: Option<[f64; 3]>,
    pub action: BotAction,
}

impl BotRow {
    pub fn connecting(name: String) -> Self {
        Self {
            name,
            status: BotStatus::Connecting,
            hp: 20.0,
            coords: None,
            action: BotAction::Waiting,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LogKind {
    System,
    Chat,
    Error,
}

#[derive(Clone, Debug)]
pub struct LogLine {
    pub text: String,
    pub kind: LogKind,
}

#[derive(Clone, Default)]
pub struct RepaintHandle(Arc<Mutex<Option<egui::Context>>>);

impl RepaintHandle {
    pub fn attach(&self, context: egui::Context) {
        if let Ok(mut slot) = self.0.lock() {
            *slot = Some(context);
        }
    }

    pub fn request(&self) {
        if let Ok(slot) = self.0.lock() {
            if let Some(context) = slot.as_ref() {
                context.request_repaint();
            }
        }
    }
}

#[derive(Clone)]
pub struct AppState {
    pub bots: Vec<BotRow>,
    pub logs: Vec<LogLine>,
    pub address: String,
    pub version: String,
    pub target: Option<String>,
    pub mode: CombatMode,
    pub swarm_mode: SwarmMode,
    pub cps: u8,
    pub started: Instant,
    pub quit: bool,
    pub swarm_active: bool,
    pub players: Vec<String>,
    pub visible_players_by_bot: HashMap<String, Vec<String>>,
    pub pending_chat: VecDeque<ChatMessage>,
    pub pending_actions: VecDeque<SwarmAction>,
    pub sneaking: bool,
    pub repaint: RepaintHandle,
}

impl AppState {
    pub fn with_settings(settings: &AppSettings) -> Self {
        let mut state = Self::default();
        state.version = settings.version.clone();
        state.mode = settings.mode;
        state.swarm_mode = settings.swarm_mode;
        state.cps = settings.cps;
        state
    }

    pub fn log(&mut self, text: impl Into<String>, kind: LogKind) {
        self.logs.push(LogLine {
            text: text.into(),
            kind,
        });
        if self.logs.len() > 1500 {
            self.logs.drain(..500);
        }
        self.repaint.request();
    }

    pub fn request_repaint(&self) {
        self.repaint.request();
    }

    pub fn online_count(&self) -> usize {
        self.bots
            .iter()
            .filter(|bot| bot.status == BotStatus::Online)
            .count()
    }

    pub fn update_visible_players(&mut self, bot_name: String, mut names: Vec<String>) {
        let swarm_names: BTreeSet<String> = self.bots.iter().map(|bot| bot.name.clone()).collect();
        names.retain(|name| !swarm_names.contains(name));
        names.sort_unstable_by_key(|name| name.to_ascii_lowercase());
        names.dedup();
        if self
            .visible_players_by_bot
            .get(&bot_name)
            .is_some_and(|visible| visible == &names)
        {
            return;
        }
        self.visible_players_by_bot.insert(bot_name, names);
        self.rebuild_player_list();
    }

    pub fn remove_bot_visibility(&mut self, bot_name: &str) {
        self.visible_players_by_bot.remove(bot_name);
        self.rebuild_player_list();
    }

    fn rebuild_player_list(&mut self) {
        let mut names = BTreeSet::new();
        for visible in self.visible_players_by_bot.values() {
            names.extend(visible.iter().cloned());
        }
        let players = names.into_iter().collect::<Vec<_>>();
        if self.players != players {
            self.players = players;
            self.repaint.request();
        }
    }
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            bots: Vec::new(),
            logs: vec![LogLine {
                text: "Интерфейс готов. Используйте только разрешенные тестовые серверы.".into(),
                kind: LogKind::System,
            }],
            address: "—".into(),
            version: "1.21.4".into(),
            target: None,
            mode: CombatMode::Cooldown,
            swarm_mode: SwarmMode::Attack,
            cps: 10,
            started: Instant::now(),
            quit: false,
            swarm_active: false,
            players: Vec::new(),
            visible_players_by_bot: HashMap::new(),
            pending_chat: VecDeque::new(),
            pending_actions: VecDeque::new(),
            sneaking: false,
            repaint: RepaintHandle::default(),
        }
    }
}

/// Validate a DNS name or IP literal with an explicit TCP port. Bracketed IPv6 is accepted.
pub fn validate_host_port(value: &str) -> Result<(String, u16), String> {
    let (host, port) = if let Some(rest) = value.strip_prefix('[') {
        let (host, port) = rest
            .split_once("]:")
            .ok_or("Укажите адрес в формате узел:порт (IPv6 заключите в скобки, например [::1]:25565)")?;
        let ip: std::net::Ipv6Addr = host.parse().map_err(|_| "Некорректный адрес IPv6")?;
        (ip.to_string(), port)
    } else {
        let (host, port) = value.rsplit_once(':').ok_or("Адрес должен иметь формат узел:порт")?;
        if host.is_empty() || host.contains(':') {
            return Err("Адрес IPv6 необходимо заключить в квадратные скобки".into());
        }
        (host.to_string(), port)
    };
    let port: u16 = port
        .parse()
        .map_err(|_| "Порт должен быть числом от 1 до 65535")?;
    if port == 0 {
        return Err("Порт должен быть числом от 1 до 65535".into());
    }
    if host.parse::<std::net::IpAddr>().is_err()
        && (host.len() > 253
            || host.is_empty()
            || !host.split('.').all(|label| {
                !label.is_empty()
                    && label.len() <= 63
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            }))
    {
        return Err("Некорректное имя узла".into());
    }
    Ok((host.to_ascii_lowercase(), port))
}

#[cfg(test)]
mod tests {
    use super::{validate_host_port, AppSettings};

    #[test]
    fn validates_ipv4_dns_and_bracketed_ipv6_targets() {
        assert_eq!(
            validate_host_port("192.168.1.20:25565").unwrap(),
            ("192.168.1.20".into(), 25565)
        );
        assert_eq!(
            validate_host_port("Test.Server:25565").unwrap(),
            ("test.server".into(), 25565)
        );
        assert_eq!(
            validate_host_port("[::1]:25565").unwrap(),
            ("::1".into(), 25565)
        );
        assert!(validate_host_port("server:0").is_err());
        assert!(validate_host_port("server:nope").is_err());
        assert!(validate_host_port("::1:25565").is_err());
    }

    #[test]
    fn settings_are_clamped_to_supported_gui_ranges() {
        let settings = AppSettings {
            bot_count: 100,
            cps: 2,
            join_delay_ms: u64::MAX,
            ..AppSettings::default()
        }
        .sanitized();
        assert_eq!(settings.bot_count, 50);
        assert_eq!(settings.cps, 6);
        assert_eq!(settings.join_delay_ms, 60_000);
    }
}
