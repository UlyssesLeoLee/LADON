"""Business logic services for the sample application."""

from __future__ import annotations
from typing import Dict, List, Optional
from threading import RLock

from .models import User, Post, Role


class UserService:
    """Service for managing users."""

    def __init__(self) -> None:
        self._users: Dict[int, User] = {}
        self._next_id: int = 1
        self._lock = RLock()

    def create_user(self, username: str, email: str) -> User:
        """Create a new user."""
        with self._lock:
            user_id = self._next_id
            self._next_id += 1
            user = User(id=user_id, username=username, email=email)
            self._users[user_id] = user
            return user

    def get_user(self, user_id: int) -> Optional[User]:
        """Get a user by ID."""
        with self._lock:
            return self._users.get(user_id)

    def list_users(self) -> List[User]:
        """List all users."""
        with self._lock:
            return list(self._users.values())

    def promote_to_admin(self, user_id: int) -> bool:
        """Promote a user to admin."""
        with self._lock:
            user = self._users.get(user_id)
            if user and Role.ADMIN not in user.roles:
                user.add_role(Role.ADMIN)
                return True
            return False

    def delete_user(self, user_id: int) -> bool:
        """Delete a user."""
        with self._lock:
            if user_id in self._users:
                del self._users[user_id]
                return True
            return False


class PostService:
    """Service for managing posts."""

    def __init__(self) -> None:
        self._posts: Dict[int, Post] = {}
        self._next_id: int = 1
        self._lock = RLock()

    def create_post(self, author_id: int, title: str, content: str) -> Post:
        """Create a new post."""
        with self._lock:
            post_id = self._next_id
            self._next_id += 1
            post = Post(
                id=post_id,
                author_id=author_id,
                title=title,
                content=content,
            )
            self._posts[post_id] = post
            return post

    def get_post(self, post_id: int) -> Optional[Post]:
        """Get a post by ID."""
        with self._lock:
            return self._posts.get(post_id)

    def list_posts_by_author(self, author_id: int) -> List[Post]:
        """List all posts by an author."""
        with self._lock:
            return [p for p in self._posts.values() if p.author_id == author_id]

    def list_published_posts(self) -> List[Post]:
        """List all published posts."""
        with self._lock:
            return [p for p in self._posts.values() if p.published]

    def publish_post(self, post_id: int) -> bool:
        """Publish a post."""
        with self._lock:
            post = self._posts.get(post_id)
            if post:
                post.publish()
                return True
            return False

    def unpublish_post(self, post_id: int) -> bool:
        """Unpublish a post."""
        with self._lock:
            post = self._posts.get(post_id)
            if post:
                post.unpublish()
                return True
            return False

    def delete_post(self, post_id: int) -> bool:
        """Delete a post."""
        with self._lock:
            if post_id in self._posts:
                del self._posts[post_id]
                return True
            return False