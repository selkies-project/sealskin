"""Logging configuration."""

from __future__ import annotations

import logging
import sys

from .settings import settings

FORMAT = "[%(asctime)s] [%(levelname)s] [%(name)s] %(message)s"
DATE_FORMAT = "%Y-%m-%d %H:%M:%S"


class OneLine(logging.Formatter):
    r"""Write a message's line breaks as `\r` and `\n`, so no logged value can start a line of its own.

    A record's traceback is appended after the message and keeps its lines.
    It runs inside the handler's own error handling, so a malformed logging
    call is reported there rather than raised to its caller.
    """

    def formatMessage(self, record: logging.LogRecord) -> str:  # noqa: N802 - logging.Formatter's name
        """Format the record with its message's line breaks escaped."""
        record.message = record.message.replace("\r", "\\r").replace("\n", "\\n")
        return super().formatMessage(record)


def setup_logging() -> None:
    """Configure the root logger from `settings.log_level`, one line per record."""
    log_level = settings.log_level.upper()
    logging.basicConfig(
        level=log_level,
        format=FORMAT,
        datefmt=DATE_FORMAT,
        stream=sys.stdout,
        force=True,
    )
    for handler in logging.getLogger().handlers:
        handler.setFormatter(OneLine(FORMAT, DATE_FORMAT))
    if log_level != "DEBUG":
        for lib in ["uvicorn", "websockets", "docker", "watchfiles", "httpx", "httpcore"]:
            logging.getLogger(lib).setLevel(logging.WARNING)
    logging.info("Logging configured with level: %s", log_level)
