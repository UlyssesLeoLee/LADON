use crate::models::{User, Post, Role};
use std::collections::HashMap;
use std::sync::{Arc, RwLock};

pub struct UserService {
    users: Arc<RwLock<HashMap<u64, User>>>,
    next_id: Arc<RwLock<u64>>,
}

impl UserService {
    pub fn new() -> Self {
        Self {
            users: Arc::new(RwLock::new(HashMap::new())),
            next_id: Arc::new(RwLock::new(1)),
        }
    }

    pub fn create_user(&self, username: String, email: String) -> User {
        let mut next_id = self.next_id.write().unwrap();
        let id = *next_id;
        *next_id += 1;

        let user = User::new(id, username, email);
        self.users.write().unwrap().insert(id, user.clone());
        user
    }

    pub fn get_user(&self, id: u64) -> Option<User> {
        self.users.read().unwrap().get(&id).cloned()
    }

    pub fn list_users(&self) -> Vec<User> {
        self.users.read().unwrap().values().cloned().collect()
    }

    pub fn promote_to_admin(&self, id: u64) -> bool {
        if let Some(user) = self.users.write().unwrap().get_mut(&id) {
            if !user.roles.contains(&Role::Admin) {
                user.roles.push(Role::Admin);
            }
            true
        } else {
            false
        }
    }
}

pub struct PostService {
    posts: Arc<RwLock<HashMap<u64, Post>>>,
    next_id: Arc<RwLock<u64>>,
}

impl PostService {
    pub fn new() -> Self {
        Self {
            posts: Arc::new(RwLock::new(HashMap::new())),
            next_id: Arc::new(RwLock::new(1)),
        }
    }

    pub fn create_post(&self, author_id: u64, title: String, content: String) -> Post {
        let mut next_id = self.next_id.write().unwrap();
        let id = *next_id;
        *next_id += 1;

        let post = Post::new(id, author_id, title, content);
        self.posts.write().unwrap().insert(id, post.clone());
        post
    }

    pub fn get_post(&self, id: u64) -> Option<Post> {
        self.posts.read().unwrap().get(&id).cloned()
    }

    pub fn list_posts_by_author(&self, author_id: u64) -> Vec<Post> {
        self.posts
            .read()
            .unwrap()
            .values()
            .filter(|p| p.author_id == author_id)
            .cloned()
            .collect()
    }

    pub fn publish_post(&self, id: u64) -> bool {
        if let Some(post) = self.posts.write().unwrap().get_mut(&id) {
            post.published = true;
            true
        } else {
            false
        }
    }
}