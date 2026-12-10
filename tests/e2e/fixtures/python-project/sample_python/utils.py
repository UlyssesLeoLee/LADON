"""Utility functions for the sample application."""

from __future__ import annotations
import hashlib
from datetime import datetime


def format_timestamp(ts: datetime) -> str:
    """Format a timestamp as HH:MM:SS (day N)."""
    epoch = datetime(1970, 1, 1)
    delta = ts - epoch
    total_seconds = int(delta.total_seconds())
    days = total_seconds // 86400
    hours = (total_seconds % 86400) // 3600
    minutes = (total_seconds % 3600) // 60
    seconds = total_seconds % 60
    return f"{hours:02}:{minutes:02}:{seconds:02} (day {days})"


def truncate_string(s: str, max_len: int) -> str:
    """Truncate a string to max_len characters, adding ellipsis if needed."""
    if len(s) <= max_len:
        return s
    return s[:max_len - 3] + "..."


def calculate_hash(input_str: str) -> int:
    """Calculate a hash of the input string."""
    return int(hashlib.sha256(input_str.encode()).hexdigest(), 16)


def slugify(text: str) -> str:
    """Convert text to a URL-friendly slug."""
    import re
    text = text.lower()
    text = re.sub(r'[^\w\s-]', '', text)
    text = re.sub(r'[\s_-]+', '-', text)
    return text.strip('-')


def parse_tags(text: str) -> list[str]:
    """Parse comma-separated tags from text."""
    return [tag.strip() for tag in text.split(',') if tag.strip()]


# Async utilities for FastAPI integration
async def async_sleep(duration: float) -> None:
    """Async sleep wrapper."""
    import asyncio
    await asyncio.sleep(duration)


async def fetch_with_retry(
    url: str,
    max_retries: int = 3,
    backoff: float = 1.0,
) -> dict:
    """Fetch a URL with exponential backoff retry."""
    import aiohttp
    async with aiohttp.ClientSession() as session:
        for attempt in range(max_retries):
            try:
                async with session.get(url) as response:
                    response.raise_for_status()
                    return await response.json()
            except Exception as e:
                if attempt == max_retries - 1:
                    raise
                await async_sleep(backoff * (2 ** attempt))
    raise RuntimeError("Should not reach here")