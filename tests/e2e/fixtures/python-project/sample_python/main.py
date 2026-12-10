"""Main entry point for the sample application."""

from sample_python import UserService, PostService, User, Post, Role


def main() -> None:
    """Run the sample application."""
    print("Starting Sample Python Application")

    # Initialize services
    user_service = UserService()
    post_service = PostService()

    # Create users
    alice = user_service.create_user("alice", "alice@example.com")
    bob = user_service.create_user("bob", "bob@example.com")

    print(f"Created user: {alice.username} (id={alice.id})")
    print(f"Created user: {bob.username} (id={bob.id})")

    # Promote alice to admin
    user_service.promote_to_admin(alice.id)
    print(f"Promoted {alice.username} to admin: {alice.is_admin()}")

    # Create posts
    post1 = post_service.create_post(
        alice.id,
        "Hello World",
        "This is my first post!",
    )
    post2 = post_service.create_post(
        bob.id,
        "Python Tips",
        "Here are some Python tips...",
    )

    print(f"Created post: {post1.title} by user {post1.author_id}")
    print(f"Created post: {post2.title} by user {post2.author_id}")

    # Add tags and publish
    post1.add_tag("intro")
    post1.add_tag("welcome")
    post_service.publish_post(post1.id)

    post2.add_tag("python")
    post2.add_tag("tutorial")
    post_service.publish_post(post2.id)

    # List published posts
    published = post_service.list_published_posts()
    print(f"\nPublished posts ({len(published)}):")
    for post in published:
        print(f"  - {post.title} (tags: {', '.join(post.tags)})")

    print("\nApplication completed successfully!")


if __name__ == "__main__":
    main()