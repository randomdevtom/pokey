//! One-time pairing with a short magic-wormhole code like `7-guitar-ocean`.
//!
//! The code drives a SPAKE2 handshake through the public magic-wormhole
//! mailbox server, so only someone holding the code can complete it. Both
//! sides then swap their iroh endpoint ids, name and color; the host also
//! says which edge the friend sits on.

use anyhow::{Context, Result, anyhow, bail};
use iroh::EndpointId;
use magic_wormhole::{AppConfig, AppID, Code, MailboxConnection, Wormhole, rendezvous};
use serde::{Deserialize, Serialize};

use crate::config::{Color, Edge, Friend, Profile};

const APP_ID: &str = "github.com/randomdevtom/pokey/pair";
const PAIRING_VERSION: u16 = 0;
/// Words in the code after the number: `7-guitar-ocean`.
const CODE_WORDS: usize = 2;

#[derive(Debug, Serialize, Deserialize)]
struct Offer {
    version: u16,
    endpoint_id: String,
    name: String,
    color: Color,
    /// Set by the host only: the edge of the receiver's desktop that leads to
    /// the host.
    edge: Option<Edge>,
    /// Who already sits where on the sender's side (endpoint ids), so both
    /// sides can see a seat is taken before anyone is replaced. Missing
    /// from older Pokeys.
    #[serde(default)]
    seated: Option<Vec<(Edge, String)>>,
}

/// Someone already sitting on one of my sides.
#[derive(Debug, Clone)]
pub struct Seated {
    pub edge: Edge,
    pub id: EndpointId,
    pub name: String,
}

fn app_config() -> AppConfig<serde_json::Value> {
    AppConfig {
        id: AppID::new(APP_ID),
        rendezvous_url: rendezvous::DEFAULT_RENDEZVOUS_SERVER.into(),
        app_version: serde_json::json!({ "pokey": PAIRING_VERSION }),
    }
}

/// Creates a pairing code, hands it to `show_code`, and waits for the friend
/// to join. `friend_edge` is the edge of my desktop that leads to the friend,
/// or `None` to only put them on my friends list.
pub async fn host(
    me: &Profile,
    my_id: EndpointId,
    friend_edge: Option<Edge>,
    seated: &[Seated],
    show_code: impl FnOnce(&str),
) -> Result<Friend> {
    let mailbox = MailboxConnection::create(app_config(), CODE_WORDS)
        .await
        .context("could not reach the pairing server")?;
    show_code(&mailbox.code().to_string());
    let wormhole = Wormhole::connect(mailbox)
        .await
        .context("pairing failed (wrong code?)")?;
    let theirs = exchange(
        wormhole,
        &offer(me, my_id, friend_edge.map(Edge::mirror), seated),
    )
    .await?;
    if let Some(edge) = friend_edge {
        check_seats(edge, seated, &theirs, my_id)?;
    }
    friend_from(theirs, my_id, friend_edge)
}

/// Joins the pairing started by the friend with `code`.
pub async fn join(
    code: &str,
    me: &Profile,
    my_id: EndpointId,
    seated: &[Seated],
) -> Result<Friend> {
    let code: Code = code
        .trim()
        .parse()
        .map_err(|e| anyhow!("invalid pairing code: {e}"))?;
    let mailbox = MailboxConnection::connect(app_config(), code, false)
        .await
        .context("could not reach the pairing server, or the code has expired")?;
    let wormhole = Wormhole::connect(mailbox)
        .await
        .context("pairing failed (wrong code?)")?;
    let theirs = exchange(wormhole, &offer(me, my_id, None, seated)).await?;
    // No edge from the host: friends list only.
    let edge = theirs.edge;
    if let Some(edge) = edge {
        check_seats(edge, seated, &theirs, my_id)?;
    }
    friend_from(theirs, my_id, edge)
}

const INVITE_APP_ID: &str = "github.com/randomdevtom/pokey/party";

fn invite_config() -> AppConfig<serde_json::Value> {
    AppConfig {
        id: AppID::new(INVITE_APP_ID),
        rendezvous_url: rendezvous::DEFAULT_RENDEZVOUS_SERVER.into(),
        app_version: serde_json::json!({ "pokey": PAIRING_VERSION }),
    }
}

/// Makes a short code (like `7-guitar-ocean`) for one person to join a
/// party with, hands it to `show_code`, and gives them the long party code
/// when they type it in.
pub async fn invite(party_code: &str, show_code: impl FnOnce(&str)) -> Result<()> {
    let mailbox = MailboxConnection::create(invite_config(), CODE_WORDS)
        .await
        .context("could not reach the pairing server")?;
    show_code(&mailbox.code().to_string());
    let mut wormhole = Wormhole::connect(mailbox)
        .await
        .context("the invite failed (wrong code?)")?;
    wormhole.send_json(&party_code).await?;
    wormhole.close().await?;
    Ok(())
}

/// Turns a short invite code into the long party code.
pub async fn redeem(code: &str) -> Result<String> {
    let code: Code = code
        .trim()
        .parse()
        .map_err(|e| anyhow!("that isn't a party code: {e}"))?;
    let mailbox = MailboxConnection::connect(invite_config(), code, false)
        .await
        .context("could not reach the pairing server, or the code has expired")?;
    let mut wormhole = Wormhole::connect(mailbox)
        .await
        .context("joining failed (wrong code?)")?;
    let party: String = wormhole
        .receive_json()
        .await?
        .context("the host sent something that isn't a party")?;
    wormhole.close().await?;
    Ok(party)
}

/// A short code like `7-guitar-ocean`, not a long party code.
pub fn is_short_code(code: &str) -> bool {
    let code = code.trim();
    code.split('-').count() == CODE_WORDS + 1
        && code
            .split('-')
            .next()
            .is_some_and(|n| n.parse::<u32>().is_ok())
}

fn offer(me: &Profile, my_id: EndpointId, edge: Option<Edge>, seated: &[Seated]) -> Offer {
    Offer {
        version: PAIRING_VERSION,
        endpoint_id: my_id.to_string(),
        name: me.name.clone(),
        color: me.color,
        edge,
        seated: Some(seated.iter().map(|s| (s.edge, s.id.to_string())).collect()),
    }
}

/// Both sides run this on the same facts and reach the same answer, so
/// either both save the pairing or neither does: the friend would sit at
/// `edge` on my side and I at its mirror on theirs, and neither seat may
/// hold someone else.
fn check_seats(edge: Edge, seated: &[Seated], theirs: &Offer, my_id: EndpointId) -> Result<()> {
    let their_id = theirs.endpoint_id.as_str();
    if let Some(taken) = seated
        .iter()
        .find(|s| s.edge == edge && s.id.to_string() != their_id)
    {
        bail!(
            "{} would sit on your {edge} side, where {} already is. Move {} to your other side or forget them first, then pair again.",
            theirs.name,
            taken.name,
            taken.name
        );
    }
    let their_seat = edge.mirror();
    let mine = my_id.to_string();
    if let Some(list) = &theirs.seated
        && list.iter().any(|(e, id)| *e == their_seat && *id != mine)
    {
        bail!(
            "You would sit on {}'s {their_seat} side, but someone already sits there. Pair from your other side, or ask {} to make room first.",
            theirs.name,
            theirs.name
        );
    }
    Ok(())
}

async fn exchange(mut wormhole: Wormhole, mine: &Offer) -> Result<Offer> {
    wormhole.send_json(mine).await?;
    let theirs: Offer = wormhole
        .receive_json()
        .await?
        .context("friend sent an invalid pairing message")?;
    wormhole.close().await?;
    if theirs.version != PAIRING_VERSION {
        bail!(
            "friend's Pokey uses pairing version {}, this one uses {PAIRING_VERSION}: update both",
            theirs.version
        );
    }
    Ok(theirs)
}

fn friend_from(theirs: Offer, my_id: EndpointId, edge: Option<Edge>) -> Result<Friend> {
    let id: EndpointId = theirs
        .endpoint_id
        .parse()
        .context("friend sent an invalid endpoint id")?;
    if id == my_id {
        bail!("you can't pair a computer with itself");
    }
    Ok(Friend {
        id,
        name: crate::config::tidy_name(&theirs.name),
        color: theirs.color,
        edge,
        blocked: false,
    })
}

#[cfg(test)]
mod tests {
    use iroh::SecretKey;

    use super::*;

    /// Talks to the public mailbox server, so it is not run by default:
    /// `cargo test -- --ignored`.
    #[tokio::test]
    #[ignore = "needs the public magic-wormhole server"]
    async fn host_and_join_pair_up() {
        let host_id = SecretKey::generate().public();
        let join_id = SecretKey::generate().public();
        let host_profile = Profile {
            name: "Host".into(),
            color: "#ff0000".parse().unwrap(),
        };
        let join_profile = Profile {
            name: "Joiner".into(),
            color: "#0000ff".parse().unwrap(),
        };

        let (code_tx, code_rx) = tokio::sync::oneshot::channel();
        let host = tokio::spawn(async move {
            host(&host_profile, host_id, Some(Edge::Right), &[], |code| {
                code_tx.send(code.to_string()).unwrap();
            })
            .await
        });
        let code = code_rx.await.unwrap();
        let joined = join(&code, &join_profile, join_id, &[]).await.unwrap();
        let hosted = host.await.unwrap().unwrap();

        assert_eq!(hosted.id, join_id);
        assert_eq!(hosted.name, "Joiner");
        assert_eq!(hosted.edge, Some(Edge::Right));
        assert_eq!(joined.id, host_id);
        assert_eq!(joined.name, "Host");
        assert_eq!(joined.edge, Some(Edge::Left));
    }

    fn offer_from(id: EndpointId, name: &str, seated: Option<Vec<(Edge, String)>>) -> Offer {
        Offer {
            version: PAIRING_VERSION,
            endpoint_id: id.to_string(),
            name: name.into(),
            color: Color::DEFAULT,
            edge: None,
            seated,
        }
    }

    #[test]
    fn nobody_is_pushed_out_of_their_seat() {
        let me = SecretKey::generate().public();
        let sam = SecretKey::generate().public();
        let kim = SecretKey::generate().public();
        let kims_seat = |edge| Seated {
            edge,
            id: kim,
            name: "Kim".into(),
        };
        // Sam would sit on my right, where Kim is.
        let err = check_seats(
            Edge::Right,
            &[kims_seat(Edge::Right)],
            &offer_from(sam, "Sam", None),
            me,
        )
        .unwrap_err();
        assert!(err.to_string().contains("where Kim already is"), "{err}");
        // My left is free: fine.
        check_seats(
            Edge::Left,
            &[kims_seat(Edge::Right)],
            &offer_from(sam, "Sam", None),
            me,
        )
        .unwrap();
        // Sam re-pairing in the seat they already have: fine.
        let sams_seat = Seated {
            edge: Edge::Right,
            id: sam,
            name: "Sam".into(),
        };
        check_seats(Edge::Right, &[sams_seat], &offer_from(sam, "Sam", None), me).unwrap();
        // I'd sit on Sam's left, where someone else already is.
        let theirs = offer_from(sam, "Sam", Some(vec![(Edge::Left, kim.to_string())]));
        let err = check_seats(Edge::Right, &[], &theirs, me).unwrap_err();
        assert!(err.to_string().contains("Sam's left side"), "{err}");
        // Older Pokeys don't say who sits where: allowed.
        check_seats(Edge::Right, &[], &offer_from(sam, "Sam", None), me).unwrap();
    }
}
