# แผน: ขยาย AI ใน Kaleido — AI Chat Agent (kubectl-equivalent) + Contextual AI

## Context

ตอนนี้ AI ในแอปมีแค่ Traffic filter helper (`crate::ai::suggest_query`) + chat sandbox ใน Preferences ซึ่งเป็น single-shot เท่านั้น เป้าหมายใหม่: **AI Chat แบบ agent** ที่ผู้ใช้พิมพ์บอกว่า "อยากทำอะไรใน cluster นี้" แล้ว AI เรียก tools ที่ครอบคลุมงาน kubectl ได้เกือบทั้งหมด **โดยทำได้เท่าที่ RBAC role/permission ของ kubeconfig ผู้ใช้อนุญาต** และมี contextual AI ช่วยจุดอื่นในแอปด้วย

## พื้นฐานที่มีอยู่แล้ว (ใช้ต่อ ไม่สร้างใหม่)

- **BYOK client** `src/ai.rs`: 19 providers → 3 wire formats (`OpenAiCompatible` / `Anthropic` / `Gemini`), key อยู่ OS keyring (`read_key/save_key/delete_key`), pattern คือ blocking `*_sync` + `ureq` ครอบด้วย `spawn_blocking` — แต่ยังไม่มี tool calling
- **Write ops library** `src/k8s/ops.rs`: delete, patch (dry-run ก่อนเสมอ), apply (SSA), scale, restart, cordon/drain, cronjob suspend/trigger, yaml apply, `mcp_exec` (bounded exec) — chat tools จะเรียกพวกนี้ตรง ๆ
- **MCP layer** `src/mcp/server.rs` (~30 tools) + `policy.rs`: เอามาเป็น reference ของ schema/bounds/semantics, และ pattern `kaleido_can_i` (server.rs:1157-1166) ใช้ `SelfSubjectAccessReview` — จะ reuse pattern นี้ทำ permission precheck
- **Async-to-UI**: `Task<T>` (`src/task.rs`) + poll ทุกเฟรม
- **UI**: chat bubbles มีต้นแบบใน `prefs.rs:934` (`chat_bubble`), markdown ผ่าน `egui_commonmark` (ใช้แล้วใน `helm.rs:1002`), drawer ลอยแบบ `details.rs`, hotbar แก้ได้ที่ `ui/catalog.rs:99-165`, ไอคอนวาดเองใน `glyph.rs` (ต้องเพิ่ม `Icon::Sparkle`)
- RBAC ปัจจุบันเป็น reactive (403 → `StoreState::AccessDenied`) — ไม่มี proactive check ยกเว้น `can_i`

## Phase 1 — AI Chat Agent (งานหลัก)

### 1.1 แตกโมดูล AI และเพิ่ม tool calling

แปลง `src/ai.rs` → `src/ai/` (`mod.rs` = ของเดิม re-export ให้ path `crate::ai::*` เดิมไม่พัง, `tools.rs`, `agent.rs`)

**`src/ai/mod.rs`** เพิ่ม:
- `pub struct ToolDef { name, description, parameters(JSON schema), write: bool }`
- `pub struct ToolCall { id, name, arguments }`
- `pub enum TurnOutput { Text(String), ToolCalls(Vec<ToolCall>) }`
- `pub async fn agent_turn(provider, endpoint, model, key, system: &str, messages: &Value, tools: &[ToolDef]) -> Result<TurnOutput>` — เหมือน `chat_sync` แต่ (a) ใส่ tool declarations ตาม format ของแต่ละ wire: OpenAI-compat (`tools` + `tool_calls` + `role:"tool"` results), Anthropic (`tools` + `tool_use` blocks + `tool_result`), Gemini (`function_declarations` + `functionCall`/`functionResponse`), (b) `max_tokens: 2048`, (c) รับ messages array (multi-turn) ไม่ flatten แบบ prefs
- `pub async fn complete(...)` — single-shot สำหรับ feature ย่อยใน Phase 2 (explain/summarize: system + 1 user message → String)

### 1.2 Tool registry — `src/ai/tools.rs`

`pub struct Tool { def: ToolDef, run: async fn(Arc<Connection>, Value) -> Result<Value> }` + `pub fn registry() -> Vec<Tool>` และ `pub async fn can(cluster, verb, group, resource, ns, name) -> Result<bool>` (SSAR แบบ can_i)

**Read tools (รันอัตโนมัติ, bounded output เลียนแบบ MCP):** `list_clusters`, `list_kinds`, `list_resources(kind, ns, limit≤100)`, `get_resource(kind, ns, name)`, `get_pod_logs(tail≤200 บรรทัด, cap 30KB)`, `get_events(ns/obj)`, `get_metrics(pod/node)`, `list_helm_releases`, `get_helm_release`, `query_traffic` (reuse grammar เดิม), `service_map`, `can_i`
**Write tools (ต้อง Approve ก่อนรัน):** `scale`, `restart`, `delete`, `patch` (dry-run validate ตอน execute ตาม ops.rs), `apply_yaml`, `cordon`/`uncordon`, `drain`, `suspend_cronjob`, `trigger_cronjob`, `exec_pod` (bounded แบบ `mcp_exec`), `helm_rollback`/`helm_uninstall`, `open_port_forward` (ไม่รันตรง — emit `Action::ForwardDialog` เปิด dialog เดิมให้กรอก)
- ทุก result ผ่าน size bounds; `get_resource` บน Secret → แดก `data` ออก (ให้ค่า default false, ทำ setting `ai_reveal_secrets` ใน prefs AI section)
- ทุก tool result บันทึกลง audit trail เดียวกับ `src/mcp/history.rs`

### 1.3 Permission model (หัวใจของ requirement)

1. **Precheck**: ก่อน execute write tool ใด ๆ → `can()` สร้าง `SelfSubjectAccessReview` (verb/group/resource/subresource/name ที่ mapping จาก kind) ถ้า denied → ไม่รัน, ส่ง denial เป็น tool result ให้ AI อธิบายผู้ใช้ว่า role ไม่พอ + แนะนำ RBAC ที่ต้องขอ
2. **Approval UI**: write tool ต้องมี Action card ในแชตให้กด **Approve/Reject** ทุกครั้ง (Approve เดี่ยวต่อ card; การ์ดแสดง kind/ns/name + argument ที่ decode อ่านง่าย เช่น patch diff ย่อ)
3. **Defense in depth**: cluster RBAC เช็คซ้ำตอน execute จริงอยู่แล้ว, 403 ที่หลุด precheck → เป็น error tool result
4. Read tools รันเลย (เหมือน `kubectl get`) และ 403 ก็แสดงเป็น result

### 1.4 Agent loop — UI-driven step machine (ไม่ loop ใน task)

เก็บ state ใน `ChatState` (บน `App`, ไม่ใช่ per-ClusterView):
```rust
pub struct ChatMessage { role, content, tool_calls: Vec<...>, tool_result, card: Option<ApprovalCard>, cluster: String }
pub struct ChatState { messages: Vec<ChatMessage>, input, target: Option<String> (cluster id),
  step: Option<Task<TurnOutput>>, pending: Vec<ToolCall>, iterations: usize, error }
```
Flow ต่อเนื่อง: ผู้ใช้ส่งข้อความ → spawn `agent_turn` → ถ้า `Text` = จบ turn / ถ้า `ToolCalls` → แยกเป็น read (รันทันที per tool ด้วย Task ย่อย แล้วแนบ result เข้า messages แล้ว spawn รอบต่อไป) และ write (เป็น pending card รอ Approve; Approve = รัน + แนบ result + spawn รอบถัดไป, Reject = แนบ "user declined" result + spawn ต่อ) — cap **10 iterations/turn** (overflow → บอกผู้ใช้ให้แยกคำถาม)

System prompt (`agent.rs`) ฉีด context: cluster id/context + apiserver version, kinds ที่ cluster serve (`ResourceInfo`), page/selection ปัจจุบัน (kind/ns/name), namespaces ที่เลือกไว้, identity principle: "tools run as the user's kubeconfig identity — check `can_i` when unsure, propose destructive ops only after confirming intent"

### 1.5 Chat UI — `src/ui/chat.rs` (drawer ขวา, ใช้ได้ทุก screen)

- เพิ่ม `Icon::Sparkle` ใน `glyph.rs` + hotbar button (กลุ่มล่าง เหนือ Gear ที่ `ui/catalog.rs:142-159`) → `Action::ToggleChat` ใน `app.rs` (apply + shortcuts Ctrl/Cmd+J + entry ใน `ui::palette`)
- Drawer ลอยขวา pattern เดียวกับ `details.rs` วาดบน cluster screen และบน Catalog/Preferences ด้วย (panel ลอยแบบเดียวกัน)
- Layout: header (target-cluster dropdown จาก connected clusters, default = cluster ที่เปิดอยู่ / last connected; ปุ่ม clear) → transcript `ScrollArea::stick_to_bottom` → bubbles แบบ `chat_bubble` เดิม, คำตอบ AI render ด้วย `CommonMarkViewer` (cache ต่อ message แบบ `helm.rs`), **tool cards** (ชื่อ tool + args อ่านง่าย + status: pending→ปุ่ม Approve/Reject, running→Spinner, ok/error) → input row + Send (Enter), empty state = suggestion chips ("why is pod x crashing?", "scale checkout to 5 replicas", "show failed pods", …)
- Poll `ChatState.step` ใน `App::poll_background` arm ใหม่ + `request_repaint_after(150ms)` ระหว่างรัน

### 1.6 Settings/Prefs

- เพิ่ม `ai_chat_model: Option<String>` (override model สำหรับ chat เผื่ออยากใช้ model แรงกว่า traffic helper) + `ai_reveal_secrets: bool` ใน `src/settings.rs` และแถว UI ใน `prefs.rs` AI section; ใช้ key/endpoint/provider เดิมทั้งหมด

## Phase 2 — Contextual AI assists (feature อื่นที่เอา AI ไปช่วยได้)

ทั้งหมดใช้ `ai::complete()` แบบ single-shot + render markdown:
1. **Explain & Diagnose**: ปุ่ม "Ask AI" ใน details drawer (ข้อมูล: object + events + conditions + log tail) → แผงคำอธิบายว่าทำไม CrashLoop/Pending/403 + วิธีแก้; ปุ่มเดียวกันบน error banner
2. **YAML assist** ใน dock create/yaml editor (`yaml.rs`/`create.rs`): Generate from description / Fix / Explain — คำตอบที่เป็น YAML แสดงเป็น diff/preview ก่อนใส่ editor
3. **Log analysis** ใน logs dock: "Summarize errors" → สรุป error patterns จาก tail
4. **Helm assist** (`helm.rs`): อธิบาย values / แนะนำ values.yaml จากคำอธิบาย
5. **Traffic page** ต่อยอดเดิม: ปุ่ม "explain this spike" จาก capture summary

ลำดับแนะนำ: (1) → (2) ก่อน เพราะคุณค่าสูงสุด ส่วน (3)-(5) ตามหลัง

## Phase 3 — Streaming + polish (ทำหลังเสถียร)

- SSE streaming (`data:` events) สำหรับ chat ทั้ง 3 wire formats + slot แบบ `Arc<Mutex<String>>` ให้ UI อ่าน partial text ต่อเฟรม
- Persist chat history, export transcript, ความสามารถ watch ต่อเนื่องในแชต

## ไฟล์ที่แตะ (สรุป)

| ไฟล์ | งาน |
|---|---|
| `src/ai.rs` → `src/ai/{mod,tools,agent}.rs` | tool calling, registry, loop+prompt |
| `src/ui/chat.rs` (ใหม่), `src/ui/mod.rs`, `src/ui/glyph.rs`, `src/ui/catalog.rs` | drawer UI, Icon::Sparkle, hotbar |
| `src/app.rs` | `ChatState`, `Action::ToggleChat`, poll arm, shortcut, palette entry |
| `src/settings.rs`, `src/ui/prefs.rs` | `ai_chat_model`, `ai_reveal_secrets` |
| `src/k8s/ops.rs` | เพิ่ม helper mapping kind→(group/resource/subresource) สำหรับ SSAR (ถ้ายังไม่มี) |

## ข้อควรทำก่อนเริ่ม

Git status มีงานค้างที่ยังไม่ commit (`src/ai.rs`, `src/ui/network.rs`, `src/ui/prefs.rs`) — **commit ก่อนเริ่ม** เพื่อมี checkpoint ก่อน batch ใหญ่ (ตาม parallel-task policy)

## Verification

1. `cargo check && cargo clippy && cargo test` (มี snapshot tests ที่ `tests/ui.rs` — เพิ่ม test เปิด drawer + render tool card)
2. รันแอปจริงด้วย clusters ของผู้ใช้ (ตาม project AGENTS.md — ไม่ใช้ demo mode) แล้วทดสอบ: ถาม "list failed pods in ns X" (read รันเลย), "scale deployment Y to 3" (เห็น card → Approve → สำเร็จ / Reject → AI ตอบต่อ), "delete pod Z" ด้วย kubeconfig ที่ role ไม่พอ → เห็น SSAR denial อธิบายกลับ
3. ทดสอบทั้ง provider กลุ่ม OpenAI-compat และ Anthropic (Gemini ถ้ามี key) เพราะ tool-call wire format ต่างกัน 3 แบบ
4. Offline/demo cluster: tools ที่ต้องใช้ SSAR/exec ต้องแสดง error สุภาพ (`is_offline` guard แบบ MCP)