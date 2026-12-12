//! Pokey's logo (assets/pokey.svg), as 64 px RGBA for the window and tray.

pub const SIZE: u32 = 64;

const RGBA: &[u8] = include_bytes!("../assets/pokey-64.rgba");

/// The logo, RGBA. `dimmed` greys it out (the door is closed).
pub fn rgba(dimmed: bool) -> Vec<u8> {
    if !dimmed {
        return RGBA.to_vec();
    }
    RGBA.as_chunks::<4>()
        .0
        .iter()
        .flat_map(|&[r, g, b, a]| {
            let luma = (u32::from(r) * 3 + u32::from(g) * 6 + u32::from(b)) / 10;
            let grey = (luma * 3 / 4) as u8;
            [grey, grey, grey, a]
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logo_is_square_and_dims() {
        assert_eq!(RGBA.len(), (SIZE * SIZE * 4) as usize);
        let dim = rgba(true);
        assert_eq!(dim.len(), RGBA.len());
        assert!(
            dim.as_chunks::<4>()
                .0
                .iter()
                .all(|p| p[0] == p[1] && p[1] == p[2])
        );
    }
}
