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
