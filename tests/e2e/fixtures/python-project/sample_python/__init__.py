"""Sample Python package for testing file discovery."""

from .models import User, Post, Role
from .services import UserService, PostService
from .utils import format_timestamp, truncate_string, calculate_hash

__all__ = [
    "User",
    "Post",
    "Role",
    "UserService",
    "PostService",
    "format_timestamp",
    "truncate_string",
    "calculate_hash",
]

__version__ = "0.1.0"