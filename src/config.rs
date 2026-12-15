//! Persistent settings: who I am, who my friend is, and the door settings.
//!
//! Stored as `config.toml` plus the iroh secret key in `secret.key`, both in
//! the platform config directory (or `$POKEY_CONFIG_DIR` when set).

use std::{
    fmt, fs,
    path::{Path, PathBuf},
    str::FromStr,
};

use anyhow::{Context, Result, bail};
use iroh::{EndpointId, SecretKey};
use serde::{Deserialize, Serialize};

/// Which edge of my desktop the friend's desktop is attached to.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum Edge {
    Left,
    #[default]
    Right,
    Top,
    Bottom,
}

impl Edge {
    /// The same border seen from the other computer.
    pub fn mirror(self) -> Edge {
        match self {
            Edge::Left => Edge::Right,
            Edge::Right => Edge::Left,
            Edge::Top => Edge::Bottom,
            Edge::Bottom => Edge::Top,
        }
    }
}

impl fmt::Display for Edge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Edge::Left => "left",
            Edge::Right => "right",
            Edge::Top => "top",
            Edge::Bottom => "bottom",
        })
    }
}

impl FromStr for Edge {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        Ok(match s.to_ascii_lowercase().as_str() {
            "left" => Edge::Left,
            "right" => Edge::Right,
            "top" => Edge::Top,
            "bottom" => Edge::Bottom,
            other => bail!("unknown edge {other:?}, expected left, right, top or bottom"),
        })
    }
}

/// An RGB color, written as `#rrggbb`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Color {
    pub const DEFAULT: Color = Color {
        r: 0xff,
        g: 0x6b,
        b: 0x1a,
    };
}

impl Default for Color {
    fn default() -> Self {
        Color::DEFAULT
    }
}

impl fmt::Display for Color {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
    }
}

impl FromStr for Color {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        let hex = s.strip_prefix('#').unwrap_or(s);
        if hex.len() != 6 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
            bail!("invalid color {s:?}, expected #rrggbb");
        }
        let channel = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).expect("validated hex");
        Ok(Color {
            r: channel(0),
            g: channel(2),
            b: channel(4),
        })
    }
}

impl TryFrom<String> for Color {
    type Error = anyhow::Error;

    fn try_from(s: String) -> Result<Self> {
        s.parse()
    }
}

impl From<Color> for String {
    fn from(c: Color) -> String {
        c.to_string()
    }
}

/// How I appear to my friend.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    pub name: String,
    pub color: Color,
}

/// The longest name shown: longer ones are cut.
pub const MAX_NAME: usize = 32;

/// A name as Pokey shows it: no control characters or line breaks, no
/// surrounding spaces, at most [`MAX_NAME`] characters. Applied to my own
/// name and to every name a neighbor sends.
pub fn tidy_name(name: &str) -> String {
    let tidy = tidy_text(name, MAX_NAME);
    if tidy.is_empty() {
        "Someone".into()
    } else {
        tidy
    }
}

/// Text from a neighbor (a window's title), made safe to show: no control
/// characters, at most `max` characters.
pub fn tidy_text(text: &str, max: usize) -> String {
    let cleaned: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    cleaned
        .trim()
        .chars()
        .take(max)
        .collect::<String>()
        .trim_end()
        .to_string()
}

impl Default for Profile {
    fn default() -> Self {
        let name = std::env::var("USER")
            .or_else(|_| std::env::var("USERNAME"))
            .unwrap_or_else(|_| "friend".into());
        Profile {
            name,
            color: Color::DEFAULT,
        }
    }
}

/// A paired friend.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Friend {
    #[serde(with = "endpoint_id_string")]
    pub id: EndpointId,
    pub name: String,
    pub color: Color,
    /// The edge of my desktop that leads to this friend, when they sit
    /// next to me (outside a party). `None`: on my friends list only.
    #[serde(default)]
    pub edge: Option<Edge>,
    /// Kept out: my door stays closed to them alone.
    #[serde(default)]
    pub blocked: bool,
}

/// Someone in a party.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Member {
    #[serde(with = "endpoint_id_string")]
    pub id: EndpointId,
    pub name: String,
    pub color: Color,
}

/// The most people in one party (the circle gets too long to follow).
pub const MAX_PARTY: usize = 8;

/// The party I'm in: kept across restarts, so an update doesn't break it up.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Party {
    /// Whose party it is: they keep the list and the code.
    #[serde(with = "endpoint_id_string")]
    pub host: EndpointId,
    /// The secret in the party's code.
    pub token: u64,
    /// The host's battle mode switch, which counts for everyone.
    #[serde(default)]
    pub battle: bool,
    /// Everyone, the host too, in their order around the circle.
    pub members: Vec<Member>,
}

impl Party {
    /// My two neighbors around the circle, by the edge of my desktop that
    /// leads to them: the one before me on my left, the one after on my
    /// right. Two people sit side by side (the first on the left), not in a
    /// circle of two.
    pub fn seats(&self, me: EndpointId) -> Vec<(EndpointId, Edge)> {
        let n = self.members.len();
        let Some(i) = self.members.iter().position(|m| m.id == me) else {
            return Vec::new();
        };
        if n < 2 {
            return Vec::new();
        }
        if n == 2 {
            let other = self.members[1 - i].id;
            return vec![(other, if i == 0 { Edge::Right } else { Edge::Left })];
        }
        vec![
            (self.members[(i + n - 1) % n].id, Edge::Left),
            (self.members[(i + 1) % n].id, Edge::Right),
        ]
    }

    /// The code anyone can join with: the host's id and the secret.
    pub fn code(&self) -> String {
        party_code(self.host, self.token)
    }
}

/// A party code: the host's id and the secret, in letters and digits.
pub fn party_code(host: EndpointId, token: u64) -> String {
    let mut bytes = host.as_bytes().to_vec();
    bytes.extend_from_slice(&token.to_be_bytes());
    base32(&bytes)
}

/// Reads a party code back: the host and the secret.
pub fn parse_party_code(code: &str) -> Result<(EndpointId, u64)> {
    let clean: String = code
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_lowercase();
    let bytes = unbase32(&clean).context("that isn't a party code")?;
    if bytes.len() != 40 {
        bail!("that isn't a party code (wrong length)");
    }
    let host: [u8; 32] = bytes[..32].try_into().expect("length checked");
    let host = EndpointId::from_bytes(&host).context("that party code is damaged")?;
    let token = u64::from_be_bytes(bytes[32..].try_into().expect("length checked"));
    Ok((host, token))
}

const BASE32: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";

fn base32(bytes: &[u8]) -> String {
    let mut out = String::new();
    let (mut buffer, mut bits) = (0u32, 0);
    for &b in bytes {
        buffer = (buffer << 8) | u32::from(b);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(BASE32[((buffer >> bits) & 31) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(BASE32[((buffer << (5 - bits)) & 31) as usize] as char);
    }
    out
}

fn unbase32(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let (mut buffer, mut bits) = (0u32, 0);
    for c in text.bytes() {
        let v = BASE32.iter().position(|&b| b == c)? as u32;
        buffer = (buffer << 5) | v;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
        }
    }
    Some(out)
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub me: Profile,
    /// Paired friends: my friends list; those with an edge sit next to me.
    pub friends: Vec<Friend>,
    /// The party I'm in, if any.
    pub party: Option<Party>,
    /// When set, the door keeps its last state across launches.
    pub keep_door_open: bool,
    /// The door state when Pokey last ran. Only used with `keep_door_open`.
    pub door_open: bool,
    /// Turns off installing new releases automatically.
    pub auto_update_off: bool,
    /// Turns off gun effects (bullet holes, bangs) on my screen.
    pub effects_off: bool,
    /// Visitors can't take my windows.
    pub steal_off: bool,
    /// Visiting shows the neighbor's screen in the small bubble instead of
    /// over my whole screen.
    pub whole_screen_off: bool,
    /// The Pokey window in dark colors.
    pub dark: bool,
    /// Battle mode: visitors and I can shoot each other's pointers, and
    /// nobody gets flicked. Counts with a neighbor who has it on too.
    pub battle: bool,
    /// The guns picked in the gun shop, which the gun key goes through
    /// (empty: all of them).
    pub guns: Vec<crate::protocol::Weapon>,
}

impl Config {
    /// The first paired friend, if any.
    pub fn friend(&self) -> Option<&Friend> {
        self.friends.first()
    }

    /// The friend behind that edge of my desktop.
    pub fn friend_on(&self, edge: Edge) -> Option<&Friend> {
        self.friends.iter().find(|f| f.edge == Some(edge))
    }

    /// Seats a newly paired friend: they replace whoever sat behind the same
    /// edge, and an earlier pairing with them.
    pub fn set_friend(&mut self, friend: Friend) {
        self.friends.retain(|f| f.id != friend.id);
        if friend.edge.is_some() {
            for f in &mut self.friends {
                if f.edge == friend.edge {
                    f.edge = None;
                }
            }
        }
        self.friends.push(friend);
    }

    pub fn forget_friend(&mut self, id: EndpointId) {
        self.friends.retain(|f| f.id != id);
    }

    pub fn forget_all_friends(&mut self) {
        self.friends.clear();
    }

    /// Whether the door starts open: closed on every launch unless
    /// "keep door open" is on, in which case it is as it was left.
    pub fn door_on_launch(&self) -> bool {
        self.keep_door_open && self.door_open
    }
}

/// The directory holding `config.toml` and `secret.key`.
#[derive(Debug, Clone)]
pub struct Store {
    dir: PathBuf,
}

const CONFIG_FILE: &str = "config.toml";
const SECRET_FILE: &str = "secret.key";

impl Store {
    pub fn at(dir: impl Into<PathBuf>) -> Self {
        Store { dir: dir.into() }
    }

    /// `$POKEY_CONFIG_DIR`, or the platform config directory.
    pub fn default_location() -> Result<Self> {
        if let Some(dir) = std::env::var_os("POKEY_CONFIG_DIR") {
            return Ok(Store::at(dir));
        }
        let dirs = directories::ProjectDirs::from("", "", "pokey")
            .context("could not find a config directory")?;
        Ok(Store::at(dirs.config_dir()))
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn config_path(&self) -> PathBuf {
        self.dir.join(CONFIG_FILE)
    }

    pub fn load_config(&self) -> Result<Config> {
        let path = self.config_path();
        match fs::read_to_string(&path) {
            Ok(text) => {
                toml::from_str(&text).with_context(|| format!("reading {}", path.display()))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    pub fn save_config(&self, config: &Config) -> Result<()> {
        let text = toml::to_string_pretty(config)?;
        self.write_atomic(CONFIG_FILE, text.as_bytes())
    }

    /// Reads the config from disk, applies `change` and saves it. Changing
    /// only what you own keeps edits made by another process (for example
    /// `pokey pair` while Pokey runs).
    pub fn update(&self, change: impl FnOnce(&mut Config)) -> Result<Config> {
        let mut config = self.load_config()?;
        change(&mut config);
        self.save_config(&config)?;
        Ok(config)
    }

    /// Loads this computer's iroh identity, creating it on first use.
    pub fn secret_key(&self) -> Result<SecretKey> {
        let path = self.dir.join(SECRET_FILE);
        match fs::read_to_string(&path) {
            Ok(text) => {
                let bytes = decode_hex32(text.trim())
                    .with_context(|| format!("invalid key in {}", path.display()))?;
                Ok(SecretKey::from_bytes(&bytes))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let key = SecretKey::generate();
                self.write_atomic(SECRET_FILE, encode_hex(&key.to_bytes()).as_bytes())?;
                Ok(key)
            }
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    fn write_atomic(&self, name: &str, contents: &[u8]) -> Result<()> {
        fs::create_dir_all(&self.dir)
            .with_context(|| format!("creating {}", self.dir.display()))?;
        let tmp = self.dir.join(format!(".{name}.tmp"));
        fs::write(&tmp, contents).with_context(|| format!("writing {}", tmp.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
        }
        let path = self.dir.join(name);
        fs::rename(&tmp, &path).with_context(|| format!("writing {}", path.display()))?;
        Ok(())
    }
}

fn encode_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn decode_hex32(s: &str) -> Result<[u8; 32]> {
    if s.len() != 64 || !s.is_ascii() {
        bail!("expected 64 hex characters");
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16)?;
    }
    Ok(out)
}

mod endpoint_id_string {
    use iroh::EndpointId;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(id: &EndpointId, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(id)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<EndpointId, D::Error> {
        let s = String::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn names_are_tidied() {
        assert_eq!(super::tidy_name("  Sam\n\u{7}  "), "Sam");
        assert_eq!(super::tidy_name("\n\t"), "Someone");
        assert_eq!(
            super::tidy_name(&"x".repeat(1000)).chars().count(),
            super::MAX_NAME
        );
        assert_eq!(super::tidy_name("Zoë 🐧"), "Zoë 🐧");
        assert_eq!(super::tidy_text("a\u{1b}[31mb", 10), "a [31mb");
    }

    use super::*;

    #[test]
    fn edge_mirror_is_opposite_and_involutive() {
        for edge in [Edge::Left, Edge::Right, Edge::Top, Edge::Bottom] {
            assert_ne!(edge.mirror(), edge);
            assert_eq!(edge.mirror().mirror(), edge);
        }
        assert_eq!(Edge::Right.mirror(), Edge::Left);
        assert_eq!(Edge::Top.mirror(), Edge::Bottom);
    }

    #[test]
    fn color_parses_and_prints() {
        let c: Color = "#12aBef".parse().unwrap();
        assert_eq!(
            c,
            Color {
                r: 0x12,
                g: 0xab,
                b: 0xef
            }
        );
        assert_eq!(c.to_string(), "#12abef");
        assert!("#12345".parse::<Color>().is_err());
        assert!("#zzzzzz".parse::<Color>().is_err());
    }

    #[test]
    fn door_closed_on_launch_unless_kept_open() {
        let mut config = Config {
            door_open: true,
            ..Config::default()
        };
        assert!(
            !config.door_on_launch(),
            "door must start closed by default"
        );

        config.keep_door_open = true;
        assert!(config.door_on_launch());

        config.door_open = false;
        assert!(!config.door_on_launch());
    }

    #[test]
    fn config_round_trips_through_store() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::at(dir.path());

        assert_eq!(store.load_config().unwrap(), Config::default());

        let friend_id = SecretKey::generate().public();
        let mut config = Config {
            keep_door_open: true,
            ..Config::default()
        };
        config.set_friend(Friend {
            id: friend_id,
            name: "Alex".into(),
            color: "#00ff88".parse().unwrap(),
            edge: Some(Edge::Left),
            blocked: false,
        });
        store.save_config(&config).unwrap();

        assert_eq!(store.load_config().unwrap(), config);
    }

    #[test]
    fn secret_key_is_created_once_and_reused() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::at(dir.path());

        let first = store.secret_key().unwrap();
        let second = store.secret_key().unwrap();
        assert_eq!(first.public(), second.public());
    }

    fn member(n: u8) -> Member {
        Member {
            id: iroh::SecretKey::from_bytes(&[n; 32]).public(),
            name: format!("m{n}"),
            color: Color::DEFAULT,
        }
    }

    #[test]
    fn a_party_code_round_trips() {
        let host = member(1).id;
        let code = party_code(host, 0xdead_beef_1234_5678);
        assert_eq!(
            parse_party_code(&code).unwrap(),
            (host, 0xdead_beef_1234_5678)
        );
        assert_eq!(
            parse_party_code(&format!("  {}  ", code.to_lowercase())).unwrap(),
            (host, 0xdead_beef_1234_5678)
        );
        assert!(parse_party_code("nonsense").is_err());
    }

    #[test]
    fn the_party_circle_agrees_on_both_sides() {
        for n in 2..=5u8 {
            let party = Party {
                host: member(1).id,
                token: 1,
                battle: false,
                members: (1..=n).map(member).collect(),
            };
            for a in &party.members {
                for (b, edge) in party.seats(a.id) {
                    let back = party.seats(b);
                    assert!(
                        back.contains(&(a.id, edge.mirror())),
                        "{n} members: {} sees {} on its {edge}, not mirrored",
                        a.name,
                        b
                    );
                }
            }
        }
        let alone = Party {
            host: member(1).id,
            token: 1,
            battle: false,
            members: vec![member(1)],
        };
        assert!(alone.seats(member(1).id).is_empty());
    }
}
