use crate::config::Config;
use anyhow::Result;
use cairo::{Context, FontSlant, FontWeight, Format, ImageSurface};
pub fn label(provider: &str) -> &'static str {
    match provider {
        "claude" => "CL",
        "codex" => "CX",
        _ => "GM",
    }
}
pub fn color(s: &str) -> (f64, f64, f64) {
    let n = u32::from_str_radix(s.trim_start_matches('#'), 16).unwrap_or(0);
    (
        ((n >> 16) & 255) as f64 / 255.,
        ((n >> 8) & 255) as f64 / 255.,
        (n & 255) as f64 / 255.,
    )
}
fn text(ctx: &Context, value: &str, y: f64, height: f64, size: f64) -> Result<()> {
    let mut size = size;
    ctx.select_font_face("Sans", FontSlant::Normal, FontWeight::Bold);
    ctx.set_font_size(size);
    while ctx.text_extents(value)?.width() > 58. && size > 8. {
        size -= 1.;
        ctx.set_font_size(size);
    }
    let ext = ctx.text_extents(value)?;
    ctx.move_to(
        (64. - ext.width()) / 2. - ext.x_bearing(),
        y + (height - ext.height()) / 2. - ext.y_bearing(),
    );
    ctx.show_text(value)?;
    Ok(())
}
pub fn surface(provider: &str, config: &Config, percent: Option<f64>) -> Result<ImageSurface> {
    let surface = ImageSurface::create(Format::ARgb32, 64, 64)?;
    let ctx = Context::new(&surface)?;
    let (r, g, b) = color(&config.background_color);
    ctx.set_source_rgb(r, g, b);
    let radius = 12.;
    for (x, y, start) in [
        (51., 13., -90f64),
        (51., 51., 0.),
        (13., 51., 90.),
        (13., 13., 180.),
    ] {
        ctx.arc(x, y, radius, start.to_radians(), (start + 90.).to_radians());
    }
    ctx.close_path();
    ctx.fill()?;
    let (r, g, b) = color(config.colors.get(provider));
    ctx.set_source_rgb(r, g, b);
    if !config.show_percent {
        text(&ctx, label(provider), 0., 64., 32.)?;
    } else {
        let value = percent.map(|p| format!("{p:.0}%")).unwrap_or("—".into());
        if config.show_label {
            text(&ctx, label(provider), 1., 26., 20.)?;
            text(&ctx, &value, 27., 34., 26.)?;
        } else {
            text(&ctx, &value, 0., 64., 36.)?;
        }
    }
    drop(ctx);
    surface.flush();
    Ok(surface)
}
pub fn pixmap(provider: &str, config: &Config, percent: Option<f64>) -> Vec<ksni::Icon> {
    let Ok(mut s) = surface(provider, config, percent) else {
        return vec![];
    };
    let stride = s.stride() as usize;
    let Ok(data) = s.data() else { return vec![] };
    let mut argb = Vec::with_capacity(64 * 64 * 4);
    for y in 0..64 {
        for pixel in data[y * stride..y * stride + 256].as_chunks::<4>().0 {
            argb.extend_from_slice(&u32::from_ne_bytes(*pixel).to_be_bytes());
        }
    }
    vec![ksni::Icon {
        width: 64,
        height: 64,
        data: argb,
    }]
}
