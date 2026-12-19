//! Local QR code rendering for authenticator setup.
//!
//! The QR code is encoded in-process by the pure-Rust `qrcode` crate and
//! rendered as an inline SVG. No network service or image host is involved.

use qrcode::render::svg;
use qrcode::QrCode;

fn code_for(data: &str) -> Result<QrCode, String> {
    QrCode::new(data.as_bytes()).map_err(|error| format!("Could not encode the QR code: {error}"))
}

fn svg_from_code(code: &QrCode) -> String {
    let rendered = code
        .render::<svg::Color>()
        .min_dimensions(256, 256)
        .quiet_zone(true)
        .dark_color(svg::Color("#000000"))
        .light_color(svg::Color("#ffffff"))
        .build();
    // The SVG is embedded inline in the panel, where an XML declaration is
    // unnecessary and some browsers ignore it when set through innerHTML.
    rendered
        .split_once("?>")
        .map(|(_, svg)| svg.to_string())
        .unwrap_or(rendered)
}

/// Renders the exact input data as an inline SVG QR code.
pub fn svg_for_data(data: &str) -> Result<String, String> {
    let code = code_for(data)?;
    Ok(svg_from_code(&code))
}

/// Renders the exact `otpauth://` URI that the authenticator app should scan.
pub fn svg_for_uri(uri: &str) -> Result<String, String> {
    svg_for_data(uri)
}

#[cfg(test)]
mod tests {
    use super::*;
    use qrcode::Color;

    #[test]
    fn qr_svg_decodes_to_the_exact_otpauth_uri() {
        let uri = crate::totp::otpauth_uri(
            "Crafthost",
            "owner name",
            "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ",
        );
        let code = code_for(&uri).expect("QR code encodes the otpauth URI");
        let modules = code.width();
        let quiet = 4usize;
        let scale = 8usize;
        let side = (modules + quiet * 2) * scale;
        let mut image = rqrr::PreparedImage::prepare_from_greyscale(side, side, |x, y| {
            let mx = x / scale;
            let my = y / scale;
            let inside = mx >= quiet && my >= quiet && mx < quiet + modules && my < quiet + modules;
            if !inside {
                return 255;
            }
            match code[(mx - quiet, my - quiet)] {
                Color::Dark => 0,
                Color::Light => 255,
            }
        });
        let grids = image.detect_grids();
        assert_eq!(grids.len(), 1, "the generated QR code must be detectable");
        let (_, decoded) = grids[0].decode().expect("the generated QR code decodes");
        assert_eq!(
            decoded, uri,
            "the QR code must contain the exact otpauth URI"
        );

        let svg = svg_for_uri(&uri).expect("SVG renders");
        assert!(
            svg.starts_with("<svg "),
            "inline SVG has no XML declaration"
        );
        assert!(svg.ends_with("</svg>"));
        assert_eq!(svg, svg_from_code(&code));
    }
}
