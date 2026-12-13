"""Integration tests for the sample Python application."""

import pytest
from sample_python import UserService, PostService, User, Post, Role


class TestUserService:
    """Tests for UserService."""

    def test_create_user(self) -> None:
        service = UserService()
        user = service.create_user("testuser", "test@example.com")

        assert user.username == "testuser"
        assert user.email == "test@example.com"
        assert user.id == 1
        assert user.roles == [Role.USER]

    def test_get_user(self) -> None:
        service = UserService()
        user = service.create_user("testuser", "test@example.com")

        retrieved = service.get_user(user.id)
        assert retrieved is not None
        assert retrieved.username == "testuser"
        assert retrieved.id == user.id

    def test_get_nonexistent_user(self) -> None:
        service = UserService()
        assert service.get_user(999) is None

    def test_list_users(self) -> None:
        service = UserService()
        service.create_user("user1", "user1@example.com")
        service.create_user("user2", "user2@example.com")

        users = service.list_users()
        assert len(users) == 2
        assert {u.username for u in users} == {"user1", "user2"}

    def test_promote_to_admin(self) -> None:
        service = UserService()
        user = service.create_user("regular", "regular@example.com")
        assert not user.is_admin()

        result = service.promote_to_admin(user.id)
        assert result is True

        promoted = service.get_user(user.id)
        assert promoted is not None
        assert promoted.is_admin()

    def test_promote_nonexistent_user(self) -> None:
        service = UserService()
        result = service.promote_to_admin(999)
        assert result is False

    def test_delete_user(self) -> None:
        service = UserService()
        user = service.create_user("todelete", "delete@example.com")
        assert service.get_user(user.id) is not None

        result = service.delete_user(user.id)
        assert result is True
        assert service.get_user(user.id) is None

    def test_delete_nonexistent_user(self) -> None:
        service = UserService()
        result = service.delete_user(999)
        assert result is False


class TestPostService:
    """Tests for PostService."""

    def test_create_post(self) -> None:
        user_service = UserService()
        post_service = PostService()

        user = user_service.create_user("author", "author@example.com")
        post = post_service.create_post(user.id, "Test Post", "Content here")

        assert post.title == "Test Post"
        assert post.content == "Content here"
        assert post.author_id == user.id
        assert post.id == 1
        assert not post.published
        assert post.tags == []

    def test_get_post(self) -> None:
        user_service = UserService()
        post_service = PostService()

        user = user_service.create_user("author", "author@example.com")
        post = post_service.create_post(user.id, "Test", "Content")

        retrieved = post_service.get_post(post.id)
        assert retrieved is not None
        assert retrieved.title == "Test"

    def test_list_posts_by_author(self) -> None:
        user_service = UserService()
        post_service = PostService()

        user1 = user_service.create_user("author1", "a1@example.com")
        user2 = user_service.create_user("author2", "a2@example.com")

        post_service.create_post(user1.id, "Post 1", "Content 1")
        post_service.create_post(user1.id, "Post 2", "Content 2")
        post_service.create_post(user2.id, "Post 3", "Content 3")

        user1_posts = post_service.list_posts_by_author(user1.id)
        assert len(user1_posts) == 2
        assert all(p.author_id == user1.id for p in user1_posts)

    def test_publish_post(self) -> None:
        user_service = UserService()
        post_service = PostService()

        user = user_service.create_user("author", "author@example.com")
        post = post_service.create_post(user.id, "Draft", "Content")

        assert not post.published

        result = post_service.publish_post(post.id)
        assert result is True

        published = post_service.get_post(post.id)
        assert published is not None
        assert published.published

    def test_add_tags(self) -> None:
        user_service = UserService()
        post_service = PostService()

        user = user_service.create_user("author", "author@example.com")
        post = post_service.create_post(user.id, "Test", "Content")

        post.add_tag("tag1")
        post.add_tag("tag2")
        post.add_tag("tag1")  # Duplicate should be ignored

        assert post.tags == ["tag1", "tag2"]

    def test_list_published_posts(self) -> None:
        user_service = UserService()
        post_service = PostService()

        user = user_service.create_user("author", "author@example.com")
        post_service.create_post(user.id, "Draft 1", "Content")
        post2 = post_service.create_post(user.id, "Draft 2", "Content")
        post3 = post_service.create_post(user.id, "Draft 3", "Content")

        post_service.publish_post(post2.id)
        post_service.publish_post(post3.id)

        published = post_service.list_published_posts()
        assert len(published) == 2
        assert all(p.published for p in published)


class TestModels:
    """Tests for data models."""

    def test_user_is_admin(self) -> None:
        user = User(id=1, username="admin", email="admin@example.com", roles=[Role.ADMIN])
        assert user.is_admin()

        user2 = User(id=2, username="regular", email="regular@example.com")
        assert not user2.is_admin()

    def test_user_add_role(self) -> None:
        user = User(id=1, username="user", email="user@example.com")
        user.add_role(Role.ADMIN)
        assert user.is_admin()

    def test_post_publish_unpublish(self) -> None:
        post = Post(id=1, author_id=1, title="Test", content="Content")
        assert not post.published

        post.publish()
        assert post.published

        post.unpublish()
        assert not post.published