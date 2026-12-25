use gpui_kit::{Bounds, Hsla, Pixels, Window, fill, point, px, size};

/// Draws lines and blocks edge to edge, so that they join between rows. Fonts leave gaps.
/// Returns false for characters left to the font.
pub fn paint(character: char, bounds: Bounds<Pixels>, color: Hsla, window: &mut Window) -> bool {
    if let Some((x, y, width, height, opacity)) = block(character) {
        let area = Bounds::new(
            point(bounds.left() + bounds.size.width * x, bounds.top() + bounds.size.height * y),
            size(bounds.size.width * width, bounds.size.height * height),
        );
        window.paint_quad(fill(area, color.opacity(opacity)));
        return true;
    }
    let Some(arms) = arms(character) else { return false };
    let center = bounds.center();
    for (weight, horizontal, toward_start) in
        [(arms[0], true, true), (arms[1], true, false), (arms[2], false, true), (arms[3], false, false)]
    {
        if weight == 0 {
            continue;
        }
        let half = px(weight as f32 / 2.0);
        let area = match (horizontal, toward_start) {
            (true, true) => (point(bounds.left(), center.y - half), point(center.x + half, center.y + half)),
            (true, false) => (point(center.x - half, center.y - half), point(bounds.right(), center.y + half)),
            (false, true) => (point(center.x - half, bounds.top()), point(center.x + half, center.y + half)),
            (false, false) => (point(center.x - half, center.y - half), point(center.x + half, bounds.bottom())),
        };
        window.paint_quad(fill(Bounds::from_corners(area.0, area.1), color));
    }
    true
}

pub fn is_drawn(character: char) -> bool {
    matches!(character, '\u{2500}'..='\u{259f}') && (block(character).is_some() || arms(character).is_some())
}

/// The filled part of the cell and its opacity.
fn block(character: char) -> Option<(f32, f32, f32, f32, f32)> {
    Some(match character {
        '▀' => (0.0, 0.0, 1.0, 0.5, 1.0),
        '▁'..='█' => {
            let height = (character as u32 - '▁' as u32 + 1) as f32 / 8.0;
            (0.0, 1.0 - height, 1.0, height, 1.0)
        }
        '▉'..='▏' => (0.0, 0.0, 1.0 - (character as u32 - '▉' as u32 + 1) as f32 / 8.0, 1.0, 1.0),
        '▐' => (0.5, 0.0, 0.5, 1.0, 1.0),
        '░' => (0.0, 0.0, 1.0, 1.0, 0.25),
        '▒' => (0.0, 0.0, 1.0, 1.0, 0.5),
        '▓' => (0.0, 0.0, 1.0, 1.0, 0.75),
        '▔' => (0.0, 0.0, 1.0, 0.125, 1.0),
        '▕' => (0.875, 0.0, 0.125, 1.0, 1.0),
        _ => return None,
    })
}

/// The thickness of the lines to the left, right, top and bottom.
fn arms(character: char) -> Option<[u8; 4]> {
    Some(match character {
        '─' => [1, 1, 0, 0],
        '━' => [2, 2, 0, 0],
        '│' => [0, 0, 1, 1],
        '┃' => [0, 0, 2, 2],
        '┌' => [0, 1, 0, 1],
        '┐' => [1, 0, 0, 1],
        '└' => [0, 1, 1, 0],
        '┘' => [1, 0, 1, 0],
        '├' => [0, 1, 1, 1],
        '┤' => [1, 0, 1, 1],
        '┬' => [1, 1, 0, 1],
        '┴' => [1, 1, 1, 0],
        '┼' => [1, 1, 1, 1],
        '┏' => [0, 2, 0, 2],
        '┓' => [2, 0, 0, 2],
        '┗' => [0, 2, 2, 0],
        '┛' => [2, 0, 2, 0],
        '┣' => [0, 2, 2, 2],
        '┫' => [2, 0, 2, 2],
        '┳' => [2, 2, 0, 2],
        '┻' => [2, 2, 2, 0],
        '╋' => [2, 2, 2, 2],
        '╴' => [1, 0, 0, 0],
        '╵' => [0, 0, 1, 0],
        '╶' => [0, 1, 0, 0],
        '╷' => [0, 0, 0, 1],
        _ => return None,
    })
}
