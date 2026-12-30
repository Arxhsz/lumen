//! The icons, as small vector drawings on a 24 by 24 grid, so they stay sharp
//! at every size. Path letters are SVG's M, L, H, V, C and Z (absolute only),
//! plus `O x y r` for a circle and `R x y width height radius` for a box.

/// The drawing for a symbol, and whether it is filled rather than outlined.
pub fn path(symbol: char) -> Option<(&'static str, bool)> {
    let path = match symbol {
        '\u{E712}' => "O5 12 1.6 O12 12 1.6 O19 12 1.6", // more
        '\u{E713}' => "M10.34 4.79 L10.61 2.10 L13.39 2.10 L13.66 4.79 L15.92 5.72 L18.02 4.01 L19.99 5.98 L18.28 8.08 L19.21 10.34 L21.90 10.61 L21.90 13.39 L19.21 13.66 L18.28 15.92 L19.99 18.02 L18.02 19.99 L15.92 18.28 L13.66 19.21 L13.39 21.90 L10.61 21.90 L10.34 19.21 L8.08 18.28 L5.98 19.99 L4.01 18.02 L5.72 15.92 L4.79 13.66 L2.10 13.39 L2.10 10.61 L4.79 10.34 L5.72 8.08 L4.01 5.98 L5.98 4.01 L8.08 5.72 Z O12 12 3.2", // settings
        '\u{E714}' => "R2 6 13 12 2.5 M15 10.5 L21.5 7 V17 L15 13.5", // video
        '\u{E72D}' => "O18 5 2.8 O6 12 2.8 O18 19 2.8 M8.5 10.6 L15.5 6.4 M8.5 13.4 L15.5 17.6", // share
        '\u{E721}' => "O10.5 10.5 6.5 M15.5 15.5 L21 21", // search
        '\u{E73E}' => "M4 12.5 L9.5 18 L20 6.5", // tick
        '\u{E74D}' => "M4 6.5 H20 M9 6.5 V4 H15 V6.5 M6 6.5 L7 20 H17 L18 6.5 M10 10.5 V16 M14 10.5 V16", // bin
        '\u{E768}' => "M7 4.5 L20 12 L7 19.5 Z", // play
        '\u{E7A8}' => "M6 2.5 V18 H21.5 M2.5 6 H18 V21.5", // crop
        '\u{E7E8}' => "M12 3 V11 M7.5 6.2 C5 8 3.5 10.6 3.5 13 C3.5 17.7 7.3 21.5 12 21.5 C16.7 21.5 20.5 17.7 20.5 13 C20.5 10.6 19 8 16.5 6.2", // power
        '\u{E838}' => "M3 19 V5 H9.5 L12 8 H21 V19 Z", // folder
        '\u{E8A7}' => "R3 4 18 16 2.5 M3 9 H21", // window
        '\u{E8A9}' => "R3.5 3.5 7 7 1.5 R13.5 3.5 7 7 1.5 R3.5 13.5 7 7 1.5 R13.5 13.5 7 7 1.5", // grid
        '\u{E8B9}' => "R3 4 18 16 2.5 O8.5 9.5 1.6 M5 18 L10 12.5 L13.5 16 L16.5 13 L20.5 17", // picture
        '\u{E8BB}' => "M6 6 L18 18 M18 6 L6 18", // close
        '\u{E8C6}' => "O6 6 2.8 O6 18 2.8 M8.2 7.8 L20 17.5 M8.2 16.2 L20 6.5", // scissors
        '\u{E8C8}' => "R9 9 11.5 11.5 2.5 M15.5 5.5 V4 H4 V15.5 H5.5", // copy
        '\u{E921}' => "M5 12 H19", // minimise
        '\u{E922}' => "R5 5 14 14 2", // maximise
        '\u{E923}' => "R4.5 8.5 11 11 2 M8.5 5 H19 V15.5", // restore
        '\u{E946}' => "O12 12 9 M12 11 V16.5 M12 7.5 V8", // info
        '\u{E9E9}' => "M3.5 7 H12.5 M17.5 7 H20.5 M3.5 17 H6.5 M11.5 17 H20.5 O15 7 2.5 O9 17 2.5", // sliders
        '\u{E70F}' => "M4 20 L5 15.5 L16 4.5 L19.5 8 L8.5 19 Z M13.5 7 L17 10.5", // pencil
        '\u{E722}' => "M3 8 H7 L9 5 H15 L17 8 H21 V19 H3 Z O12 13 3.5", // camera
        '\u{E74F}' => "M3 9 H7 L12 5 V19 L7 15 H3 Z M16 9 L22 15 M22 9 L16 15", // no sound
        '\u{E767}' => "M3 9 H7 L12 5 V19 L7 15 H3 Z M15.5 9 C17 10.5 17 13.5 15.5 15 M18.5 6.5 C22 9.5 22 14.5 18.5 17.5", // sound
        '\u{E7F4}' => "R3 4 18 12 2 M8 20 H16 M12 16 V20", // the PC
        '\u{E720}' => "R9 3 6 11 3 M5.5 11 C5.5 19.5 18.5 19.5 18.5 11 M12 17.5 V21", // microphone
        '\u{E71A}' => "R6 6 12 12 2", // stop
        '\u{E74E}' => "M4 4 H16 L20 8 V20 H4 Z M8 4 V9 H15 V4 M7 20 V13 H17 V20", // save
        '\u{E7A7}' => "M8 5 L4 9 L8 13 M4 9 H14 C17.5 9 20 11.5 20 14.5 C20 17.5 17.5 19.5 14 19.5 H10", // undo
        '\u{E710}' => "M12 5 V19 M5 12 H19", // add
        '\u{E706}' => "O12 12 4 M12 2 V5 M12 19 V22 M2 12 H5 M19 12 H22 M4.9 4.9 L7 7 M17 17 L19.1 19.1 M19.1 4.9 L17 7 M7 17 L4.9 19.1", // sun
        '\u{E70E}' => "M6 15 L12 9 L18 15", // opens upwards
        _ => return None,
    };
    Some((path, symbol == '\u{E768}' || symbol == '\u{E71A}' || symbol == '\u{E712}'))
}
