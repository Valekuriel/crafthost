//! Partner promotions shown on the Dashboard.
//!
//! The promotion data and its on/off switch live in [`VOID_HOSTING_PROMO`].
//! Nothing here sends data or makes a network call; the call to action only
//! opens the partner link in the default browser when the user clicks it.

/// One partner promotion shown on the Dashboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PartnerPromo {
    /// Set to `false` to hide the promotion.
    pub enabled: bool,
    pub sponsor: &'static str,
    pub headline: &'static str,
    pub price: &'static str,
    pub facts: &'static [&'static str],
    pub url: &'static str,
    pub cta: &'static str,
    pub disclosure: &'static str,
    pub ad_label: &'static str,
}

/// The single place to change or switch off the partner promotion.
pub const VOID_HOSTING_PROMO: PartnerPromo = PartnerPromo {
    enabled: true,
    sponsor: "Void Hosting",
    headline: "24/7 Minecraft server hosting",
    price: "Plans from €1.49/month",
    facts: &[
        "Any mods, any loader, any version",
        "DDoS protection included",
        "Nodes in Frankfurt, Germany and Stockholm, Sweden",
        "24/7 support on Discord",
    ],
    url: "https://voidhosting.vip/minecraft",
    cta: "View plans",
    disclosure: "Partner ad. Plans and availability are on their site.",
    ad_label: "Partner",
};

/// Returns the promotion when its on/off switch is set.
pub fn visible_promo(promo: &PartnerPromo) -> Option<&PartnerPromo> {
    promo.enabled.then_some(promo)
}

/// The active Dashboard promotion, if any.
pub fn active_promo() -> Option<&'static PartnerPromo> {
    visible_promo(&VOID_HOSTING_PROMO)
}

/// Opens a partner link in the default browser, with a seam for tests.
pub fn open_link_with(
    promo: &PartnerPromo,
    open: &mut dyn FnMut(&str) -> Result<(), String>,
) -> Result<(), String> {
    open(promo.url)
}

/// Opens the partner link in the default browser.
pub fn open_link(promo: &PartnerPromo) -> Result<(), String> {
    open_link_with(promo, &mut crate::join::open_url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn promo_switch_controls_visibility() {
        let enabled = PartnerPromo {
            enabled: true,
            ..VOID_HOSTING_PROMO
        };
        let disabled = PartnerPromo {
            enabled: false,
            ..VOID_HOSTING_PROMO
        };
        assert!(visible_promo(&enabled).is_some());
        assert!(visible_promo(&disabled).is_none());
        assert_eq!(
            active_promo().map(|promo| promo.sponsor),
            Some("Void Hosting")
        );
    }

    #[test]
    fn partner_label_does_not_say_sponsored() {
        let promo = active_promo().expect("promo is enabled");
        assert_eq!(promo.ad_label, "Partner");
        let lowered = promo.ad_label.to_ascii_lowercase();
        assert!(!lowered.contains("sponsor"));
        assert!(!lowered.contains("paid"));
    }

    #[test]
    fn view_plans_button_wires_the_exact_partner_link() {
        let promo = active_promo().expect("promo is enabled");
        let mut opened = Vec::new();
        open_link_with(promo, &mut |url| {
            opened.push(url.to_string());
            Ok(())
        })
        .unwrap();
        assert_eq!(
            opened,
            vec!["https://voidhosting.vip/minecraft".to_string()]
        );
        assert_eq!(promo.cta, "View plans");
        assert_eq!(promo.url, "https://voidhosting.vip/minecraft");
    }
}
