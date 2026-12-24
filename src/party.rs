//! Joining a party with its code, over a short [`PARTY_ALPN`] connection:
//! the joiner says who they are and the code's secret, the host answers with
//! the party (they're in) or a reason (they're not). After that, members
//! talk over ordinary links like friends do.

use std::time::Duration;

use anyhow::{Context, Result, bail};
use iroh::{Endpoint, EndpointAddr, EndpointId, endpoint::Connection};

use crate::{
    config::{MAX_PARTY, Member, Party, Profile},
    protocol::{Message, PARTY_ALPN, PartyInfo, PartyMember, read_message, write_message},
};

/// How long joining waits for the host.
const JOIN_TIMEOUT: Duration = Duration::from_secs(30);

/// Asks `host` to let me into their party.
pub async fn join(
    endpoint: &Endpoint,
    host: impl Into<EndpointAddr>,
    token: u64,
    me: &Profile,
) -> Result<Party> {
    let run = async {
        let conn = endpoint
            .connect(host, PARTY_ALPN)
            .await
            .context("can't reach the party's host (are they online?)")?;
        let (mut send, mut recv) = conn.open_bi().await?;
        write_message(
            &mut send,
            &Message::JoinParty {
                token,
                name: me.name.clone(),
                color: me.color,
            },
        )
        .await?;
        let answer = read_message(&mut recv)
            .await?
            .context("the host hung up without answering")?;
        conn.close(0u32.into(), b"thanks");
        match answer {
            Message::Party(info) => from_wire(&info),
            Message::PartyRefused { reason } => bail!("{reason}"),
            other => bail!("unexpected answer from the host: {other:?}"),
        }
    };
    tokio::time::timeout(JOIN_TIMEOUT, run)
        .await
        .context("the party's host didn't answer")?
}

/// Someone knocking with a party code.
pub struct Knock {
    pub id: EndpointId,
    pub token: u64,
    pub name: String,
    pub color: crate::config::Color,
    conn: Connection,
    send: iroh::endpoint::SendStream,
}

impl Knock {
    /// Reads who's knocking from a party connection.
    pub async fn read(conn: Connection) -> Result<Knock> {
        let (send, mut recv) = tokio::time::timeout(JOIN_TIMEOUT, conn.accept_bi())
            .await
            .context("the joiner said nothing")??;
        let first = tokio::time::timeout(JOIN_TIMEOUT, read_message(&mut recv))
            .await
            .context("the joiner said nothing")??
            .context("the joiner hung up")?;
        let Message::JoinParty { token, name, color } = first else {
            bail!("expected a party join, got {first:?}");
        };
        Ok(Knock {
            id: conn.remote_id(),
            token,
            name: crate::config::tidy_name(&name),
            color,
            conn,
            send,
        })
    }

    /// Answers: in (with the party) or out (with why).
    pub async fn answer(mut self, answer: Result<&Party, String>) -> Result<()> {
        let message = match answer {
            Ok(party) => Message::Party(to_wire(party)),
            Err(reason) => Message::PartyRefused { reason },
        };
        write_message(&mut self.send, &message).await?;
        let _ = self.send.finish();
        // Let the answer get there before the connection goes.
        let _ = tokio::time::timeout(Duration::from_secs(5), self.conn.closed()).await;
        Ok(())
    }
}

pub fn to_wire(party: &Party) -> PartyInfo {
    PartyInfo {
        host: *party.host.as_bytes(),
        token: party.token,
        battle: party.battle,
        members: party
            .members
            .iter()
            .map(|m| PartyMember {
                id: *m.id.as_bytes(),
                name: m.name.clone(),
                color: m.color,
            })
            .collect(),
    }
}

pub fn from_wire(info: &PartyInfo) -> Result<Party> {
    let id = |bytes: &[u8; 32]| EndpointId::from_bytes(bytes).context("a bad id in the party");
    // Each member is someone I'd connect to.
    if info.members.len() > MAX_PARTY {
        bail!("the party has more people than fit in one");
    }
    Ok(Party {
        host: id(&info.host)?,
        token: info.token,
        battle: info.battle,
        members: info
            .members
            .iter()
            .map(|m| {
                Ok(Member {
                    id: id(&m.id)?,
                    name: crate::config::tidy_name(&m.name),
                    color: m.color,
                })
            })
            .collect::<Result<_>>()?,
    })
}

/// A new party's secret: random, from a fresh key's bytes.
pub fn new_token() -> u64 {
    let key = iroh::SecretKey::generate().to_bytes();
    u64::from_be_bytes(key[..8].try_into().expect("32 bytes"))
}
