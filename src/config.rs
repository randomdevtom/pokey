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
    /// Which side of me they are on my street (left or right), outside a
    /// party. `None`: on my friends list only, off the street.
    #[serde(default)]
    pub edge: Option<Edge>,
    /// How many doors from me on that side (0: next door).
    #[serde(default)]
    pub place: u32,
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
    /// Everyone else around the circle, by the side of my street they are on
    /// leads to them, and how many doors out: half the circle after me on
    /// my right, half before me on my left. Two people sit side by side
    /// (the first on the left), not in a circle of two.
    pub fn seats(&self, me: EndpointId) -> Vec<(EndpointId, Edge, u32)> {
        let n = self.members.len();
        let Some(i) = self.members.iter().position(|m| m.id == me) else {
            return Vec::new();
        };
        if n < 2 {
            return Vec::new();
        }
        if n == 2 {
            let other = self.members[1 - i].id;
            return vec![(other, if i == 0 { Edge::Right } else { Edge::Left }, 0)];
        }
        // Halfway round each way: the right half after me, the left half
        // before me, nearest first.
        let others = n - 1;
        let right = others.div_ceil(2);
        let mut seats = Vec::new();
        for k in 0..right {
            seats.push((self.members[(i + 1 + k) % n].id, Edge::Right, k as u32));
        }
        for k in 0..others - right {
            seats.push((self.members[(i + n - 1 - k) % n].id, Edge::Left, k as u32));
        }
        seats
    }

    /// Everyone else in circle order, starting after me: walking right
    /// goes this way round, walking left the other.
    pub fn circle(&self, me: EndpointId) -> Vec<EndpointId> {
        let n = self.members.len();
        let Some(i) = self.members.iter().position(|m| m.id == me) else {
            return Vec::new();
        };
        (1..n).map(|k| self.members[(i + k) % n].id).collect()
    }

    /// The code anyone can join with: the host's id and the secret.
    pub fn code(&self) -> String {
        party_code(self.host, self.token)
    }

    /// The party's short code, like `4821-otter-mango`: the same for the
    /// whole party, for anyone, while the host is online (the host's Pokey
    /// hands out the long [`Party::code`] to whoever types it in).
    pub fn short_code(&self) -> String {
        let t = self.token;
        format!(
            "{}-{}-{}",
            1000 + t % 9000,
            PARTY_WORDS[((t >> 16) % 64) as usize],
            PARTY_WORDS[((t >> 22) % 64) as usize]
        )
    }
}

/// Words for short party codes: short, easy to say and to spell.
const PARTY_WORDS: [&str; 64] = [
    "otter", "mango", "rocket", "pickle", "tiger", "lemon", "cactus", "piano", "comet", "waffle",
    "panda", "violin", "turtle", "banjo", "maple", "noodle", "falcon", "pepper", "igloo", "walrus",
    "cherry", "dragon", "muffin", "parrot", "zebra", "candle", "hammer", "kitten", "ladder",
    "magnet", "nugget", "orbit", "pebble", "quartz", "raven", "saddle", "tulip", "unicorn",
    "velvet", "wizard", "yogurt", "anchor", "button", "cookie", "donut", "engine", "feather",
    "garlic", "hippo", "island", "jungle", "koala", "lizard", "meteor", "nectar", "olive",
    "puzzle", "rabbit", "salmon", "tomato", "toast", "basket", "pirate", "planet",
];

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
    /// Files from friends wait for me to accept them (into Downloads)
    /// instead of coming straight into the temporary folder.
    pub files_ask: bool,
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

    /// The friend next door on that side of my street.
    pub fn friend_on(&self, edge: Edge) -> Option<&Friend> {
        self.street(edge).first().copied()
    }

    /// My street on one side, nearest first.
    pub fn street(&self, edge: Edge) -> Vec<&Friend> {
        let mut side: Vec<&Friend> = self
            .friends
            .iter()
            .filter(|f| f.edge == Some(edge))
            .collect();
        side.sort_by_key(|f| f.place);
        side
    }

    /// Adds a newly paired friend (replacing an earlier pairing with
    /// them): one with a side goes next door there, pushing the others one
    /// door further.
    pub fn set_friend(&mut self, friend: Friend) {
        let (id, edge) = (friend.id, friend.edge);
        self.friends.retain(|f| f.id != friend.id);
        self.friends.push(friend);
        if edge.is_some() {
            self.place(id, edge, 0);
        }
    }

    /// Puts a friend on my street at `index` doors out on `side` (or takes
    /// them off it, with `None`), keeping everyone else in order.
    pub fn place(&mut self, id: EndpointId, side: Option<Edge>, index: usize) {
        let side = side.map(street_side);
        let old = self
            .friends
            .iter()
            .find(|f| f.id == id)
            .and_then(|f| f.edge);
        let Some(friend) = self.friends.iter_mut().find(|f| f.id == id) else {
            return;
        };
        friend.edge = side;
        for edge in [old, side].into_iter().flatten() {
            let mut row: Vec<EndpointId> = self
                .street(edge)
                .iter()
                .map(|f| f.id)
                .filter(|f| *f != id)
                .collect();
            if Some(edge) == side {
                row.insert(index.min(row.len()), id);
            }
            for (i, at) in row.iter().enumerate() {
                if let Some(f) = self.friends.iter_mut().find(|f| f.id == *at) {
                    f.place = i as u32;
                }
            }
        }
    }

    /// Older configs sat friends at the top and bottom of the screen, and
    /// at most one per side: now everyone is on the left or the right, in
    /// order.
    pub fn tidy_street(&mut self) {
        for i in 0..self.friends.len() {
            if let Some(edge @ (Edge::Top | Edge::Bottom)) = self.friends[i].edge {
                let to = street_side(edge);
                let id = self.friends[i].id;
                let end = self.street(to).len();
                self.friends[i].edge = None;
                self.place(id, Some(to), end);
            }
        }
        for edge in [Edge::Left, Edge::Right] {
            let row: Vec<EndpointId> = self.street(edge).iter().map(|f| f.id).collect();
            for (i, at) in row.iter().enumerate() {
                if let Some(f) = self.friends.iter_mut().find(|f| f.id == *at) {
                    f.place = i as u32;
                }
            }
        }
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

/// The street runs left and right only: the top goes left, the bottom
/// right.
pub fn street_side(edge: Edge) -> Edge {
    match edge {
        Edge::Left | Edge::Top => Edge::Left,
        Edge::Right | Edge::Bottom => Edge::Right,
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
                let mut config: Config =
                    toml::from_str(&text).with_context(|| format!("reading {}", path.display()))?;
                config.tidy_street();
                Ok(config)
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
        let write = || -> std::io::Result<()> {
            use std::io::Write;
            let mut file = fs::File::create(&tmp)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                file.set_permissions(fs::Permissions::from_mode(0o600))?;
            }
            file.write_all(contents)?;
            // On the disk before it takes the old one's place: a power cut
            // right after could leave an empty file, and no friends in it.
            file.sync_all()
        };
        write().with_context(|| format!("writing {}", tmp.display()))?;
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
            place: 0,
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
    fn a_party_has_one_short_code_for_everyone() {
        let party = |token| Party {
            host: iroh::SecretKey::from_bytes(&[7; 32]).public(),
            token,
            battle: false,
            members: Vec::new(),
        };
        let code = party(0x1234_5678_9abc_def0).short_code();
        assert_eq!(code, party(0x1234_5678_9abc_def0).short_code());
        assert!(crate::pairing::is_short_code(&code), "{code}");
        let number: u32 = code.split('-').next().unwrap().parse().unwrap();
        assert!((1000..10000).contains(&number), "{code}");
        assert_ne!(code, party(42).short_code());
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
                let seats = party.seats(a.id);
                // Everyone else, once each.
                assert_eq!(seats.len(), usize::from(n) - 1);
                for (b, _, _) in &seats {
                    assert!(party.seats(*b).iter().any(|(c, _, _)| *c == a.id));
                }
                // My right next door has me on their left next door.
                if n > 2 {
                    let (right, _, _) = seats
                        .iter()
                        .find(|(_, e, p)| *e == Edge::Right && *p == 0)
                        .unwrap();
                    assert!(party.seats(*right).contains(&(a.id, Edge::Left, 0)));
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

    fn street_friend(n: u8, edge: Option<Edge>, place: u32) -> Friend {
        Friend {
            id: member(n).id,
            name: format!("F{n}"),
            color: Color::DEFAULT,
            edge,
            place,
            blocked: false,
        }
    }

    fn street_names(config: &Config, edge: Edge) -> Vec<String> {
        config.street(edge).iter().map(|f| f.name.clone()).collect()
    }

    #[test]
    fn friends_go_anywhere_on_my_street_in_order() {
        let mut config = Config::default();
        for n in 1..=3 {
            config.set_friend(street_friend(n, Some(Edge::Right), 0));
        }
        // Each new one goes next door, pushing the others out.
        assert_eq!(street_names(&config, Edge::Right), ["F3", "F2", "F1"]);
        // F1 moves next door on my left; F3 to the far end on the right.
        config.place(member(1).id, Some(Edge::Left), 0);
        config.place(member(3).id, Some(Edge::Right), 9);
        assert_eq!(street_names(&config, Edge::Left), ["F1"]);
        assert_eq!(street_names(&config, Edge::Right), ["F2", "F3"]);
        // Off the street, still a friend.
        config.place(member(2).id, None, 0);
        assert_eq!(street_names(&config, Edge::Right), ["F3"]);
        assert_eq!(config.friends.len(), 3);
        assert_eq!(config.friend_on(Edge::Right).unwrap().name, "F3");
    }

    #[test]
    fn old_top_and_bottom_seats_move_onto_the_street() {
        let mut config = Config {
            friends: vec![
                street_friend(1, Some(Edge::Left), 0),
                street_friend(2, Some(Edge::Top), 0),
                street_friend(3, Some(Edge::Bottom), 0),
                street_friend(4, Some(Edge::Right), 0),
            ],
            ..Config::default()
        };
        config.tidy_street();
        assert_eq!(street_names(&config, Edge::Left), ["F1", "F2"]);
        assert_eq!(street_names(&config, Edge::Right), ["F4", "F3"]);
    }
}
