## LADON v0.1.0 Release Execution

### Scope
Execute the complete release process for LADON v0.1.0 based on WBS 58 release criteria.

### Prerequisites (from ULYS-309, ULYS-307, ULYS-308, ULYS-305, ULYS-306)
- [ ] All Critical/High bugs resolved (ULYS-307)
- [ ] Coverage >90% for all changed source files (ULYS-308)
- [ ] Documentation synchronized to terminal state (ULYS-305)
- [ ] Manual ST/UAT tests executed and recorded (ULYS-306)
- [ ] CI green, packaging verified (ULYS-309)

### Release Tasks

#### 1. Version & Changelog
- [ ] Update version in `Cargo.toml` to `0.1.0`
- [ ] Update version in `ui-prototype/Cargo.toml` to `0.1.0`
- [ ] Finalize `CHANGELOG.md` with v0.1.0 section
- [ ] Verify `design/requirements.json` and `design/testcases.json` match release scope

#### 2. CI Verification
- [ ] Run `cargo test --all` locally - all pass
- [ ] Run `cargo build --release` - success
- [ ] Verify `cargo-llvm-cov` coverage >90% for all changed files
- [ ] Check GitHub Actions `release.yml` passes (or trigger and wait)

#### 3. License & Legal
- [ ] Verify `Cargo.toml` license = "AGPL-3.0" matches LICENSE file
- [ ] Verify `ui-prototype/Cargo.toml` license = "AGPL-3.0"
- [ ] Add `LADON.wxs` and `License.rtf` to git tracking (BUG-090)

#### 4. Rust Version Consistency
- [ ] Fix `rust-version = "1.85"` vs notify-types 2.3.1 requiring 1.91 (BUG-091)
- [ ] Update MSRV in Cargo.toml if needed

#### 5. Packaging
- [ ] Run `packaging/windows/Build-Package.ps1` - verify MSI and zip outputs
- [ ] Verify `ladon.exe` and `ladon-gui.exe` have correct icons (WP20)
- [ ] Test installer on clean Windows 11 VM

#### 6. Git Tag & Release
- [ ] Create annotated tag `v0.1.0` with release notes
- [ ] Push tag to origin
- [ ] Create GitHub Release with artifacts
- [ ] Verify release page accessible

#### 7. Repository Cleanup
- [ ] Clean untracked files in root (per RSK-34)
- [ ] `git status` clean except managed files

### Deliverables
- Git tag `v0.1.0` pushed
- GitHub Release v0.1.0 with MSI, zip, and checksums
- All CI green
- Coverage report published
- Changelog updated