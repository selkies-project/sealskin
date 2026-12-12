"""The server's log lines: one per record, whatever a logged value holds."""

import logging

from app.logging_config import setup_logging


def test_a_logged_value_cannot_start_a_line_of_its_own(capsys):
    root = logging.getLogger()
    kept = root.handlers[:], root.level
    try:
        setup_logging()
        log = logging.getLogger("app.test")
        log.warning("Signed in as %s.", "admin\n[2026-01-01 00:00:00] [INFO] [app] forged\r")
        log.warning(f"Uploaded {'a.txt' + chr(10) + 'b'}.")
        try:
            raise ValueError("boom")
        except ValueError:
            log.exception("Failed for %s", "x")
        # A malformed call is the handler's to report, as without the escaping, not its caller's to catch.
        log.warning("%s %s", "x")
        lines = capsys.readouterr().out.splitlines()
    finally:
        root.handlers[:], _ = kept
        root.setLevel(kept[1])
    assert any(line.endswith("Signed in as admin\\n[2026-01-01 00:00:00] [INFO] [app] forged\\r.") for line in lines)
    assert any(line.endswith("Uploaded a.txt\\nb.") for line in lines)
    assert not any(line.startswith("[2026-01-01") for line in lines)
    # A traceback is the formatter's, and keeps its own lines.
    assert "Traceback (most recent call last):" in lines and "ValueError: boom" in lines
