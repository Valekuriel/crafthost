Crafthost 0.3.3 by Valekuriel

This is a mandatory update. It fixes the PATH repair check.

PATH repair check
- Fix PATH now reads the version from the real program. The windowed program
  used to attach a shell console over its redirected output, so the check read
  nothing even when `crafthost` worked in a normal terminal.
- The program now keeps a redirected pipe or file as the output destination.
  A real console still gets the normal console setup.
- The version is compared with the running build. It is not a hard-coded
  version number, so later builds check the correct value.
- A failed check now names the exact command, what came back or that nothing
  came back, and the exit code. It no longer shows empty quotes.
- The install checks the same states: PATH present, PATH missing, and PATH after
  the repair writes the entry.

Publisher: Valekuriel. All texts are English.
