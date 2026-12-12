"""Logging configuration."""

from __future__ import annotations

import logging
import sys

from .settings import settings


class OneLine(logging.Filter):
    r"""Write a message's line breaks as `\r` and `\n`, so no logged value can start a line of its own.

    A record's traceback is the formatter's own and keeps its lines.
    """

    def filter(self, record: logging.LogRecord) -> bool:
        """Escape the line breaks of the record's message; every record passes."""
        message = record.getMessage()
        if "\n" in message or "\r" in message:
            record.msg, record.args = message.replace("\r", "\\r").replace("\n", "\\n"), None
        return True


def setup_logging() -> None:
    """Configure the root logger from `settings.log_level`, one line per record."""
    log_level = settings.log_level.upper()
    logging.basicConfig(
        level=log_level,
        format="[%(asctime)s] [%(levelname)s] [%(name)s] %(message)s",
        datefmt="%Y-%m-%d %H:%M:%S",
        stream=sys.stdout,
        force=True,
    )
    for handler in logging.getLogger().handlers:
        handler.addFilter(OneLine())
    if log_level != "DEBUG":
        for lib in ["uvicorn", "websockets", "docker", "watchfiles", "httpx", "httpcore"]:
            logging.getLogger(lib).setLevel(logging.WARNING)
    logging.info("Logging configured with level: %s", log_level)
