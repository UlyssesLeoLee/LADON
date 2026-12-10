# Mixed Language Project

A polyglot project combining Rust, Python, and JavaScript for testing cross-language file discovery.

## Structure

```
mixed-project/
├── Cargo.toml              # Rust workspace
├── pyproject.toml          # Python package
├── package.json            # Node.js package
├── src/
│   ├── rust/               # Rust components
│   ├── python/             # Python components
│   └── js/                 # JavaScript components
└── tests/                  # Cross-language integration tests
```

## Components

### Rust Core (`src/rust/`)
High-performance core library for data processing.

### Python Services (`src/python/`)
Business logic and API layer.

### JavaScript Frontend (`src/js/`)
Web interface components.

## Building

```bash
# Rust
cargo build --release

# Python
pip install -e .

# JavaScript
npm install
npm run build
```