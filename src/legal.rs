//! Short legal texts shown in Crafthost settings and the startup Terms window.
//!
//! The owner decided these facts: there is no Impressum, the app collects
//! nothing, server data stays local, and the website stores only feedback a
//! user sends on purpose. Do not add a company, an address or a personal name.
//! Keep each text between 150 and 250 words; `legal_texts_are_short` checks it.

/// Public name of the project. There is no company or personal name here.
pub const PUBLIC_NAME: &str = "Valekuriel";

/// Public footer line, used as written.
pub const FOOTER: &str = "Private project. Free to use, no ads, no income.";

/// What "source-available" means for this project.
pub const LICENSE: &str = "Source-available. You may read the source code, but reuse, modification and redistribution are not allowed.";

/// Terms of Use. One constant, shown by the About card and the startup Terms window.
pub const TERMS: &str = r#"Crafthost is a free desktop tool by Valekuriel for setting up and running Minecraft servers on your own computer. By using Crafthost, you agree to these terms.

Crafthost is provided as it is. Valekuriel does not promise that it will work without errors, that a server will stay online, or that no data will be lost. Keep backups of your worlds and configuration.

You are responsible for your server, its players and its content. You must follow the Minecraft EULA and the rules of the mods, plugins and server software you install. Do not use Crafthost to break the law or to harm other people or their computers.

Crafthost is source-available. You may read the source code. You may not reuse, modify or redistribute the code or the app. No other license is granted.

Crafthost is free. There are no ads and no income from it. The app may check for updates; installing an update is your choice.

These terms may change when a new version is released. If you do not agree with them, do not use Crafthost."#;

/// A stable hash of the accepted text. The startup window compares this, not
/// only the app version, so a text change brings the window back while an
/// unchanged text never does.
pub fn terms_hash() -> String {
    crate::minecraft::sha256_hex(TERMS.as_bytes())
}

pub fn privacy_hash() -> String {
    crate::minecraft::sha256_hex(PRIVACY.as_bytes())
}

/// Privacy Policy. One constant, shown by the About card and the startup Terms window.
pub const PRIVACY: &str = r#"Crafthost collects nothing. There is no telemetry, no analytics, no crash reports and no account. You do not sign in, and the app does not build a profile of you.

Your server files and data stay on your own computer. Crafthost does not upload them, and it does not send them to Valekuriel or to anyone else.

The only network calls Crafthost makes on its own are the version check against the Crafthost update feed and the Modrinth catalog you open. The version check asks for the current release. The Modrinth catalog is used only when you look for mods or plugins. Downloads and connections you start use the network only because you asked for them.

The Crafthost website stores the feedback you send on purpose, and nothing else. It does not store your server files or data.

Crafthost has no ads and no income. The public name for this project is Valekuriel. This text may change with a new version of the app."#;

#[cfg(test)]
mod tests {
    use super::*;

    fn words(text: &str) -> usize {
        text.split_whitespace().count()
    }

    #[test]
    fn accepted_text_hashes_are_stable_and_document_specific() {
        assert_eq!(terms_hash(), terms_hash());
        assert_eq!(privacy_hash(), privacy_hash());
        assert_ne!(terms_hash(), privacy_hash());
        assert_eq!(terms_hash().len(), 64);
        assert_eq!(privacy_hash().len(), 64);
    }

    #[test]
    fn legal_texts_are_short_and_keep_the_owner_decisions() {
        assert!(
            (150..=250).contains(&words(TERMS)),
            "Terms of Use has {} words",
            words(TERMS)
        );
        assert!(
            (150..=250).contains(&words(PRIVACY)),
            "Privacy Policy has {} words",
            words(PRIVACY)
        );
        assert_eq!(FOOTER, "Private project. Free to use, no ads, no income.");
        assert_eq!(PUBLIC_NAME, "Valekuriel");

        for text in [TERMS, PRIVACY] {
            let lower = text.to_lowercase();
            assert!(!lower.contains("impressum"), "there is no Impressum");
            assert!(!lower.contains("gmbh"), "there is no company");
            assert!(
                !lower.contains("street") && !lower.contains("address"),
                "there is no address"
            );
        }
        for fact in [
            "no telemetry",
            "no analytics",
            "no crash reports",
            "no account",
            "server files and data stay on your own computer",
            "the only network calls crafthost makes on its own",
            "crafthost update feed",
            "modrinth",
            "feedback you send on purpose, and nothing else",
            "no ads and no income",
        ] {
            assert!(
                PRIVACY.to_lowercase().contains(fact),
                "Privacy Policy must say {fact:?}"
            );
        }
        for fact in [
            "source-available",
            "read the source code",
            "reuse, modify or redistribute",
            "minecraft eula",
            "keep backups",
        ] {
            assert!(
                TERMS.to_lowercase().contains(fact),
                "Terms of Use must say {fact:?}"
            );
        }
    }
}
