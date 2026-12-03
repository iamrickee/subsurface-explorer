//! PNG encoding for screenshots and section exports.

pub fn encode(img: &egui::ColorImage) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, img.size[0] as u32, img.size[1] as u32);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut w = enc.write_header().map_err(|e| e.to_string())?;
        let bytes: Vec<u8> = img.pixels.iter().flat_map(|c| c.to_array()).collect();
        w.write_image_data(&bytes).map_err(|e| e.to_string())?;
    }
    Ok(out)
}

#[cfg(not(target_arch = "wasm32"))]
pub fn save(path: &std::path::Path, img: &egui::ColorImage) -> Result<(), String> {
    std::fs::write(path, encode(img)?).map_err(|e| format!("{}: {e}", path.display()))
}

/// On the web, "saving" a PNG offers it as a download named after the path.
#[cfg(target_arch = "wasm32")]
pub fn save(path: &std::path::Path, img: &egui::ColorImage) -> Result<(), String> {
    let name = path.file_name().map_or("screenshot.png".into(), |n| {
        n.to_string_lossy().into_owned()
    });
    crate::web::download(&name, &encode(img)?, "image/png")
}
