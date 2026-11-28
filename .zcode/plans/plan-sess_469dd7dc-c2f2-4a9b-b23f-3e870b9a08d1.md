# เพิ่ม shell capability ให้ Kaleido MCP server

## Context

MCP server ของ Kaleido (`kaleido mcp`, stdio child process) ตอนนี้รันคำสั่งใน pod ได้เฉพาะแบบ argv ตรง (`kaleido_exec_pod` → `ops::mcp_exec`, ไม่ผ่าน shell) และไม่มีเครื่องมือรันคำสั่งบนเครื่อง local เลย ทำให้ MCP client ทำอย่าง `kubectl logs x | grep y` หรือใช้ istioctl/curl ตรวจสอบไม่ได้

ผู้ใช้เลือก: **(1)** เพิ่มทั้ง local shell tool และ pod shell mode, **(2)** ใช้ policy แยกต่างหากแบบ allowlist — คำสั่งที่อยู่ใน allowlist รันได้ทันทีโดยไม่ต้องขึ้น confirmation dialog ทุกครั้ง (fail-closed: allowlist ว่าง = ปฏิเสธทั้งหมด)

## งานที่ 1 — Tool ใหม่ `kaleido_run_shell` (local shell)

### Policy (`src/mcp/policy.rs`)
- เพิ่ม field `#[serde(default, skip_serializing_if = "BTreeSet::is_empty")] pub shell_allowlist: BTreeSet<String>` — เก็บเป็น word-prefix entry เช่น `"kubectl"`, `"kubectl get"`, `"helm list"` (version คงเป็น 1, file เก่า parse ได้เพราะ default)
- เพิ่ม method `permits_shell(&self, tool: &str, segments: &[&[String]]) -> bool`: deny ถ้า tool อยู่ใน `disabled_tools` หรือ allowlist ว่าง; อนุมัติเมื่อ **ทุก pipe segment** มีคำนำหน้าตรงกับ entry ใด entry หนึ่งแบบ word-wise prefix (entry "kubectl get" ครอบ `kubectl get pods` แต่ไม่ครอบ `kubectl delete`)
- ไม่ route ผ่าน `permits()`/`allowed_clusters` (shell เป็น local capability แยกจาก cluster) — มี inline tests ตามสไตล์เดิม รวมถึง back-compat (JSON เก่าไม่มี field ใหม่ต้อง parse ผ่าน)

### Parser/validator ใหม่ (`src/mcp/shell.rs` — โมดูลใหม่)
- Quote-aware ทั้งหมด: split pipe segments บน unquoted `|` แล้ว tokenize แต่ละ segment ด้วย `shell_split` ที่มีอยู่แล้วใน `src/ai/tools.rs:691` (reuse ถ้า semantics ตรง, ไม่งั้นทำ local impl ในโมดูลนี้)
- ปฏิเสธ (bail พร้อมข้อความชัดเจน): unquoted `;`, `&`, `$`, backtick, `(`, `)`, `<`, `>`, newline; token ใด ๆ ที่มี metachar; ความยาว command > 8192 bytes; segment > 64 words
- ตรวจกับ `policy.permits_shell` ทุก segment
- Unit tests ครอบ: quotes, pipe splitting, metachar rejection, allowlist match/miss

### Tool (`src/mcp/server.rs`)
```rust
pub struct ShellRequest {
    /// Shell command line; pipes are allowed if every segment is allowlisted.
    command: String,
    /// Working directory; defaults to the user's home directory.
    cwd: Option<String>,
    /// Timeout in seconds, default 30, maximum 120.
    timeout_seconds: Option<u32>,
}
```
- `#[tool] async fn kaleido_run_shell` — annotations `read_only_hint = false, destructive_hint = true`
- ผ่าน validation → รันใน MCP child process ด้วย `tokio::process::Command::new("sh").args(["-c", &command])` + `kill_on_drop(true)` + `.process_group(0)` (unix), cwd ตาม req (default home dir)
- Timeout → kill ทั้ง process group (`libc::kill(-pid, SIGKILL)`; เพิ่ม `libc` ใน Cargo.toml ถ้ายังไม่เป็น direct dep)
- Output: จับ stdout/stderr แยกกัน cap 100,000 bytes ต่อสตรีม (สไตล์เดียวกับ `ops::mcp_exec`) → return `{exit_code, stdout, stderr, truncated, duration_ms}`
- ไม่ใช้ bridge/confirmation dialog — allowlist คือ policy ตามที่ผู้ใช้เลือก; fail-closed message ชี้ไป Preferences → MCP
- อัปเดต `get_info` instructions ให้บอกว่ามี tool นี้และต้องเปิดใน allowlist

## งานที่ 2 — Pod shell mode ใน `kaleido_exec_pod`

- `ExecRequest` เพิ่ม `script: Option<String>` ("Shell script run with sh -c; mutually exclusive with command")
- `bridge.rs validate_mutation` กิ่ง `kaleido_exec_pod`: รับทางเลือก `script` — ต้องเป็น string, ≤ 8192 bytes, ไม่มี NUL/`\r`, control chars อื่นห้ามยกเว้น `\n` (script ที่มี newline แสดงใน dialog ได้เพราะ serde_json pretty escape \n อยู่แล้ว) — +test ใน bridge.rs ตามรูปแบบ spoofing test เดิม
- `app.rs`:
  - กิ่ง exec_pod (บรรทัด ~2848): ถ้ามี `script` → เรียก `ops::mcp_exec` ด้วย `vec!["sh", "-c", script]` (signature `mcp_exec` ไม่เปลี่ยน)
  - Dialog detail (~2999): แสดง script เมื่อมี; details key (~3021) เลือก `"script"` ก่อน `"command"`
- Label ใน prefs อัปเดตเป็น "Execute pod commands and shell scripts"

## งานที่ 3 — Preferences UI (`src/ui/prefs.rs`)

- แท็บ Capabilities: เพิ่มกลุ่ม "Local machine" มีแถว `("kaleido_run_shell", "Run local shell commands")` — toggle `disabled_tools` ใช้กลไกเดิม (prefs.rs:2448)
- แท็บ Permissions: เพิ่ม section "Shell allowlist" — `text_field` ตัวเดียว comma-separated (เช่น `kubectl, kubectl get pods, helm list`), parse/normalize เป็น word vectors ตอน save ผ่าน `Policy::save`; ใช้ shared controls จาก `src/ui/mod.rs` เท่านั้น (ผ่าน design_rules)

## งานที่ 4 — Integration tests (`tests/mcp.rs`)

ต่อจาก harness เดิม (spawn binary `mcp --demo` + JSON-RPC ผ่าน stdio, config ผ่าน `$XDG_CONFIG_HOME/kaleido/mcp.json`):
1. allowlist ว่าง → `kaleido_run_shell` error
2. allowlist `["echo"]` → `echo hello` ได้ stdout ถูกต้อง
3. `echo hello | grep hell` เมื่อ grep ไม่อยู่ใน allowlist → error; เมื่ออยู่ → ผ่าน
4. `echo a; echo b` (separator) → error เสมอ
5. `kaleido_exec_pod` ด้วย script → ผ่าน validation (demo mode จะ deny ที่ bridge ตาม design เดิม — ทดสอบระดับ validate_mutation ใน lib tests แทนสำหรับ happy path)

## ไฟล์ที่แตะ

| ไฟล์ | การเปลี่ยนแปลง |
|---|---|
| `src/mcp/policy.rs` | field + `permits_shell` + tests |
| `src/mcp/shell.rs` (ใหม่) | parser/validator + tests |
| `src/mcp/mod.rs` | `pub mod shell;` |
| `src/mcp/server.rs` | tool ใหม่ + `script` param + instructions |
| `src/mcp/bridge.rs` | validate script + test |
| `src/app.rs` | exec branch + dialog detail/details |
| `src/ui/prefs.rs` | Capabilities แถวใหม่ + allowlist editor |
| `Cargo.toml` | `libc` (ถ้ายังไม่มี) |
| `tests/mcp.rs` | integration tests |

ขอบเขตนอก: `src/ai/tools.rs` exec_pod (built-in AI tool) ไม่แตะ — งานนี้ครอบ MCP เท่านั้น

## Verification

1. `cargo test --lib` (รวม policy/shell/bridge unit tests และ design_rules)
2. `cargo test --test mcp` (integration ผ่าน stdio จริง)
3. `cargo build` แล้ว launch app (ตาม AGENTS.md workflow) — เปิด Preferences → MCP ให้ผู้ใช้เห็นแถว tool ใหม่และ allowlist editor
4. ทดลองผ่าน MCP client จริง: เพิ่ม `echo` ใน allowlist → `kaleido_run_shell` เรียก `echo hello` ได้; คำสั่งนอก allowlist → ปฏิเสธ