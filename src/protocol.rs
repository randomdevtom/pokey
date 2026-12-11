//! Messages exchanged between two paired Pokey instances.
//!
//! Each message is a `u32` big-endian length followed by a postcard payload,
//! sent on one bidirectional QUIC stream per connection.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::config::{Color, Edge};

/// iroh ALPN for the Pokey link protocol.
pub const ALPN: &[u8] = b"pokey/0";

/// Bumped on incompatible changes to [`Message`].
pub const PROTOCOL_VERSION: u16 = 0;

/// Upper bound on one frame, to reject garbage before allocating.
const MAX_FRAME: u32 = 1 << 20;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Message {
    /// First message on every connection, from both sides.
    Hello {
        version: u16,
        name: String,
        color: Color,
        door_open: bool,
    },
    /// The sender opened or closed their door.
    Door { open: bool },
    /// The sender changed their name or color.
    Profile { name: String, color: Color },
    /// The sender moved the shared border: `edge` is the edge of the
    /// sender's desktop that leads to the receiver.
    Edge { edge: Edge },
}

pub async fn write_message<W: AsyncWrite + Unpin>(writer: &mut W, message: &Message) -> Result<()> {
    let payload = postcard::to_stdvec(message)?;
    let len = u32::try_from(payload.len()).context("message too large")?;
    if len > MAX_FRAME {
        bail!("message too large: {len} bytes");
    }
    writer.write_u32(len).await?;
    writer.write_all(&payload).await?;
    writer.flush().await?;
    Ok(())
}

/// Reads the next message, or `None` if the peer finished the stream cleanly.
///
/// Not cancel-safe: do not use it directly as a `select!` branch.
pub async fn read_message<R: AsyncRead + Unpin>(reader: &mut R) -> Result<Option<Message>> {
    let len = match reader.read_u32().await {
        Ok(len) => len,
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    if len > MAX_FRAME {
        bail!("frame too large: {len} bytes");
    }
    let mut payload = vec![0; len as usize];
    reader.read_exact(&mut payload).await?;
    Ok(Some(postcard::from_bytes(&payload)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn messages_round_trip() {
        let (mut a, mut b) = tokio::io::duplex(4096);
        let messages = [
            Message::Hello {
                version: PROTOCOL_VERSION,
                name: "Alex".into(),
                color: Color::DEFAULT,
                door_open: false,
            },
            Message::Door { open: true },
            Message::Profile {
                name: "Alex".into(),
                color: Color::DEFAULT,
            },
            Message::Edge { edge: Edge::Top },
        ];
        for m in &messages {
            write_message(&mut a, m).await.unwrap();
        }
        drop(a);
        for m in &messages {
            assert_eq!(read_message(&mut b).await.unwrap().as_ref(), Some(m));
        }
        assert_eq!(read_message(&mut b).await.unwrap(), None);
    }

    #[tokio::test]
    async fn oversized_frame_is_rejected() {
        let (mut a, mut b) = tokio::io::duplex(64);
        a.write_u32(MAX_FRAME + 1).await.unwrap();
        assert!(read_message(&mut b).await.is_err());
    }
}
