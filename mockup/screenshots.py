"""Render every Crafthost mockup screen into mockup/screens/.

Run from this folder:
    python screenshots.py

Uses the Playwright Chromium that is already installed on this PC. It opens the
local index.html through file://; no server, no build step and no network.
"""

from __future__ import annotations

import sys
from pathlib import Path

from playwright.sync_api import sync_playwright

ROOT = Path(__file__).resolve().parent
OUT = ROOT / "screens"
WIDTH = 1440
HEIGHT = 960


def normalized_rust_legal(name: str) -> str:
    """Return one legal constant as it is written in src/legal.rs."""
    source = (ROOT.parent / "src" / "legal.rs").read_text(encoding="utf-8")
    marker = f'pub const {name}: &str = r#"'
    start = source.index(marker) + len(marker)
    end = source.index('"#;', start)
    return " ".join(source[start:end].split())


SHOTS = [
    ("01-servers.png", "#/servers"),
    ("02-server-console.png", "#/server/console"),
    ("03-players.png", "#/server/players"),
    ("04-mods-plugins.png", "#/server/mods"),
    ("05-files.png", "#/server/files"),
    ("06-backups.png", "#/server/backups"),
    ("07-server-settings.png", "#/server/settings"),
    ("08-test-join.png", "#/server/join"),
    ("09-app-settings.png", "#/app-settings"),
    ("10-new-server.png", "#/new-server"),
    ("11-empty-state.png", "#/empty"),
]


def main() -> int:
    OUT.mkdir(exist_ok=True)
    url = (ROOT / "index.html").as_uri()
    problems: list[str] = []
    requests: list[str] = []

    with sync_playwright() as p:
        browser = p.chromium.launch()
        page = browser.new_page(
            viewport={"width": WIDTH, "height": HEIGHT},
            device_scale_factor=1,
        )
        page.on(
            "console",
            lambda message: problems.append(f"console {message.type}: {message.text}")
            if message.type == "error"
            else None,
        )
        page.on("pageerror", lambda error: problems.append(f"page error: {error}"))
        page.on("request", lambda request: requests.append(request.url))

        def open_route(route: str) -> None:
            # A blank page first forces a fresh load for every screenshot, so
            # the route's own state is what gets captured.
            page.goto("about:blank")
            page.goto(url + route, wait_until="load")
            page.wait_for_timeout(320)

        for filename, route in SHOTS:
            open_route(route)
            width = page.evaluate("document.documentElement.scrollWidth")
            if width > WIDTH:
                problems.append(f"{filename}: page is {width}px wide (viewport {WIDTH}px)")
            page.screenshot(path=str(OUT / filename))
            print(f"{filename}: {WIDTH}x{HEIGHT}")

        # Extra state: Pro mode switched on, to show the revealed manual fields.
        open_route("#/server/settings")
        page.check("#proModeSwitch", force=True)
        page.wait_for_timeout(4200)
        page.screenshot(path=str(OUT / "12-server-settings-pro.png"))
        print("12-server-settings-pro.png: 1440x960")

        # Cheap interaction checks against the real markup.
        open_route("#/server/console")
        page.click('.tab[data-tab="players"]')
        page.wait_for_timeout(150)
        if page.evaluate("location.hash") != "#/server/players":
            problems.append("tab click did not change the hash")
        if not page.locator('.panel[data-panel="players"]').is_visible():
            problems.append("players panel did not become visible")

        open_route("#/server/console")
        page.fill("#consoleInput", "list")
        page.click("#consoleSend")
        page.wait_for_timeout(100)
        if page.locator("#consoleLineCount").inner_text() != "17 lines":
            problems.append("console line count did not follow a sent command")
        page.click("#clearConsole")
        if page.locator("#consoleLineCount").inner_text() != "0 lines":
            problems.append("console line count did not follow Clear")

        open_route("#/server/mods")
        page.fill("#modSearch", "chunky")
        page.wait_for_timeout(100)
        if page.locator('[data-name="viaversion via version"]').is_visible():
            problems.append("mod filter left a non-matching installed row visible")
        if not page.locator('[data-mod-row][data-name*="chunky"]').is_visible():
            problems.append("mod filter hid the matching installed row")
        if page.locator("#installedCount").inner_text() != "1":
            problems.append("installed count is not 1 after filtering")

        open_route("#/server/files")
        page.click('#fileRows tr[data-name="ops.json"]')
        page.wait_for_timeout(100)
        if page.locator('#fileRows tr[data-name="ops.json"]').get_attribute("class") != "is-selected":
            problems.append("file row did not become selected")
        if page.locator("#selectionLabel").inner_text() != "ops.json":
            problems.append("selected file label did not update")

        open_route("#/servers")
        page.click("[data-open-new]")
        page.wait_for_timeout(200)
        if not page.locator("#newServerOverlay").is_visible():
            problems.append("new server dialog did not open")
        page.keyboard.press("Escape")
        page.wait_for_timeout(200)
        if page.locator("#newServerOverlay").is_visible():
            problems.append("new server dialog did not close on Escape")

        open_route("#/servers")
        online_card = page.locator(".library-card.is-online")
        offline_card = page.locator(".library-card.is-offline")
        if online_card.locator(".library-status").inner_text().strip() != "Online":
            problems.append("online card does not show Online")
        if offline_card.locator(".library-status").inner_text().strip() != "Offline":
            problems.append("offline card does not show Offline")
        if online_card.locator(".library-actions .btn-primary").inner_text().strip() != "Play":
            problems.append("online card does not offer Play")
        if offline_card.locator(".library-actions .btn-primary").inner_text().strip() != "Start":
            problems.append("offline card does not offer Start")

        page.click(".library-card.is-online .btn-primary")
        page.wait_for_timeout(120)
        toast_text = page.locator(".toast").inner_text()
        if page.evaluate("location.hash") != "#/servers":
            problems.append("Play changed the route")
        if "Mockup only" not in toast_text or "running server's live console" not in toast_text:
            problems.append("Play did not show its mockup-only notice")
        if online_card.locator(".library-status").inner_text().strip() != "Online":
            problems.append("Play changed the online card status")

        page.click(".library-card.is-offline .btn-primary")
        page.wait_for_timeout(120)
        toast_text = page.locator(".toast").inner_text()
        if page.evaluate("location.hash") != "#/servers":
            problems.append("Start changed the route")
        if "Mockup only" not in toast_text or "starts this Fabric server" not in toast_text:
            problems.append("Start did not show its mockup-only notice")
        if offline_card.locator(".library-status").inner_text().strip() != "Offline":
            problems.append("Start changed the offline card status")

        page.click("[data-focus-offline]")
        page.wait_for_timeout(250)
        if page.evaluate("location.hash") != "#/servers":
            problems.append("stopped server sidebar link did not open the list")
        if not page.locator(".library-card.is-offline").evaluate(
            "el => el.classList.contains('is-focused')"
        ):
            problems.append("stopped server sidebar link did not highlight its card")

        page.click(".library-card.is-online .library-actions .btn-ghost")
        page.wait_for_timeout(150)
        if page.evaluate("location.hash") != "#/server/console":
            problems.append("Open console did not open the server view")

        open_route("#/server/settings")
        page.check("#proModeSwitch", force=True)
        if not page.locator("#proDetails").is_visible():
            problems.append("Pro mode did not reveal its manual fields")

        open_route("#/server/join")
        join_button = page.locator("[data-panel='join'] .card-head [data-mock]").first
        join_box = join_button.bounding_box()
        if not join_box or join_box["y"] + join_box["height"] > HEIGHT:
            problems.append("Test join button is not above the fold")

        open_route("#/app-settings")
        if not page.locator("#appSettingsOverlay").is_visible():
            problems.append("app settings window did not open")

        legal_from_html = page.evaluate(
            """() => Array.from(document.querySelectorAll(".about-links .legal-text")).map((el) => Array.from(el.querySelectorAll("p")).map((p) => p.textContent.trim()).join(" "))"""
        )
        try:
            expected_terms = normalized_rust_legal("TERMS")
            expected_privacy = normalized_rust_legal("PRIVACY")
        except (OSError, ValueError) as error:
            problems.append(f"could not read src/legal.rs: {error}")
        else:
            if len(legal_from_html) != 2:
                problems.append("About does not show exactly two legal texts")
            else:
                for name, actual, expected in (
                    ("Terms", legal_from_html[0], expected_terms),
                    ("Privacy", legal_from_html[1], expected_privacy),
                ):
                    if " ".join(actual.split()) != expected:
                        problems.append(f"About {name} text differs from src/legal.rs")

        page.set_viewport_size({"width": 900, "height": 960})
        for route in (
            "#/servers",
            "#/server/console",
            "#/server/players",
            "#/server/mods",
            "#/server/files",
            "#/server/backups",
            "#/server/settings",
            "#/server/join",
            "#/app-settings",
            "#/new-server",
            "#/empty",
        ):
            open_route(route)
            width = page.evaluate("document.documentElement.scrollWidth")
            if width > 900:
                problems.append(f"900px {route}: page is {width}px wide")
        page.set_viewport_size({"width": WIDTH, "height": HEIGHT})

        external_requests = sorted(
            {url for url in requests if url.startswith(("http://", "https://"))}
        )
        if external_requests:
            problems.append("external requests: " + ", ".join(external_requests[:3]))

        browser.close()

    # The two locator checks above are intentionally forgiving: if the markup
    # loses the row entirely, the count check still fails.
    if problems:
        print("\nPROBLEMS:", file=sys.stderr)
        for problem in problems:
            print(" - " + problem, file=sys.stderr)
        return 1

    print(f"\nAll {len(SHOTS) + 1} screenshots are in {OUT}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
