"""Data models for the sample application."""

from __future__ import annotations
from dataclasses import dataclass, field
from datetime import datetime
from enum import Enum
from typing import List, Optional


class Role(str, Enum):
    """User roles in the system."""
    ADMIN = "admin"
    USER = "user"
    GUEST = "guest"


@dataclass
class User:
    """User model with roles and metadata."""
    id: int
    username: str
    email: str
    created_at: datetime = field(default_factory=datetime.now)
    roles: List[Role] = field(default_factory=lambda: [Role.USER])

    def is_admin(self) -> bool:
        """Check if user has admin role."""
        return Role.ADMIN in self.roles

    def add_role(self, role: Role) -> None:
        """Add a role to the user."""
        if role not in self.roles:
            self.roles.append(role)


@dataclass
class Post:
    """Blog post model with tags and publication status."""
    id: int
    author_id: int
    title: str
    content: str
    tags: List[str] = field(default_factory=list)
    published: bool = False
    created_at: datetime = field(default_factory=datetime.now)
    updated_at: datetime = field(default_factory=datetime.now)

    def add_tag(self, tag: str) -> None:
        """Add a tag to the post."""
        if tag not in self.tags:
            self.tags.append(tag)
            self.updated_at = datetime.now()

    def publish(self) -> None:
        """Publish the post."""
        self.published = True
        self.updated_at = datetime.now()

    def unpublish(self) -> None:
        """Unpublish the post."""
        self.published = False
        self.updated_at = datetime.now()