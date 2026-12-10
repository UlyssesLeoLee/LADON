use sample_rust::{UserService, PostService};

#[test]
fn test_user_lifecycle() {
    let service = UserService::new();
    let user = service.create_user("alice".to_string(), "alice@example.com".to_string());

    assert_eq!(user.username, "alice");
    assert_eq!(service.get_user(user.id).unwrap().username, "alice");

    service.promote_to_admin(user.id);
    assert!(service.get_user(user.id).unwrap().is_admin());
}

#[test]
fn test_post_creation() {
    let user_service = UserService::new();
    let post_service = PostService::new();

    let user = user_service.create_user("bob".to_string(), "bob@example.com".to_string());
    let post = post_service.create_post(user.id, "Hello World".to_string(), "This is my first post".to_string());

    assert_eq!(post.title, "Hello World");
    assert_eq!(post.author_id, user.id);
    assert!(!post.published);

    post_service.publish_post(post.id);
    assert!(post_service.get_post(post.id).unwrap().published);
}