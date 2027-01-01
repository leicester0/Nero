# Native Agent visible-history differential: baseline and corrected backend

The historical baseline was an intentionally red diagnostic. The current test suite separately checks a corrected owner-reviewed history route and the explicit historyless opt-out. These are bounded source-oracle checks, not full parity claims. It
exercises the real native owner-host Agent and ordinary text send paths using
an actual disposable loopback HTTP provider, an explicit private profile,
the native session database, fresh host/context instances across turns, and
no live model or real credentials. It does not exercise full GUI painting or
the original runtime. It records exact synthetic request messages and
durable transcript rows. A scripted response is conditional on the actual
prior user/assistant messages received, rather than merely returning the
desired answer unconditionally.

## Source oracle and comparator limits

Pinned original Python `fc21b1988dfb20325014cc473c25430d595da5c1`:
- `tests/e2e/core/history/test_transcript_ledger.py` documents exactly-once
  history, the persisted model-view prefix on each next turn, preservation
  of display history and a fresh `chat --resume` process check.
- `tests/e2e/core/history/_helpers.py` has `identity`, `model_payload`,
  `assert_replay_equals_persisted`, `prefix_breaks` and `run_oneshot`.
  The first request of each next turn must replay the persisted non-system
  logical history, then the new user message. Tool-call IDs and arguments
  are included by the original oracle; this initial fixture is expressly
  tool-free and compares role/content, retaining exact wire metadata.
- `tests/fakes/fake_llm_provider.py` is a real recording OpenAI JSON/SSE
  loopback provider; `tests/e2e/core/parity/test_entrypoint_parity.py`
  defines eight actual entrypoint paths and context/skill/memory/tool
  canaries. Reuse that approach for eventual full comparative execution.

The upstream runtime was **not executed**: available isolated Python
3.12/3.13 lack required packages including openai and pytest, and no reviewed
pinned dependency environment or wheel cache was available. No substitute
runtime or dependencies were installed. Thus the original side is
`SOURCE_EXPECTATION_ONLY`, not measured historical output.

The user-identified public Rust implementation (unmodified Lumio donor
`9a145877cacfde43efa07115536b71c51344de75`) is a separate, older comparator.
Its `crates/hermes-agent/src/local_agent_service.rs::send_message` loads the
existing session via SessionPersistence, appends the new user turn, runs
AgentLoop, and persists the resulting sequence; `send_message_stream` also
loads existing history. Its `crates/hermes-cli/src/commands.rs::handle_cli_chat`
one-shot path instead starts with only one query and does not persist it in
that handler. Therefore a CLI one-shot benchmark is not a multiturn-session
comparison. The unchanged pinned donor was subsequently built offline using
its real native agent library and linked to a separate synthetic driver.
Three fresh donor service processes used the same fixed conditional
loopback responder and explicit disposable session storage. No real
credentials, remote providers, original user profile or tools were used.

Observed reference result: all three donor turns matched the expected
logical visible history and conditional answer, and preserved the logical
persisted prefix. The donor accumulated 1, 2, then 3 system messages and
reinserted the earlier stored rows on subsequent turns: prior row identity
and timestamp preservation were false on turns two and three. The
reviewed Nero route preserved the visible row identities and timestamps
and sent a single fixed system message on each corresponding turn.
Both runtimes therefore pass the narrow logical conversation test, with
different persistence and approval behavior. The raw synthetic donor
ledger SHA-256 is
`2de2f2fe6772e54e4490260799048d201a1e399cbbcdf22eb54774719146b1b3`.
This is an executed Rust-donor comparison, not equivalence to the newer
pinned Python reference or a live-model performance result.

A second executed unchanged donor fixture used the actual original
read-only SkillViewHandler and ReadFileHandler, with exact synthetic
arguments restricted by the standalone comparator. The donor and Nero
each completed the same three-request sequence: prior visible conversation
and question, one skill result, one project file result, and the final
advisory answer. The synthetic skill and source file bytes remained
unchanged. The donor automatically relayed both tool bodies and saved the
raw results in SQLite, even with the approval configuration enabled on
that service path; it also replaced earlier visible row identities. Nero
requires distinct owner decisions for the scoped preparation and each
exact body relay, omits raw tool payloads from the saved transcript, and
retains prior visible rows. The raw synthetic donor tool ledger SHA-256 is
b1a0086fa4af9522ec14c2a4836874b22eb75426f47cddb6a5cf0d45e90c6884.
This is a bounded comparison of two real read-only handlers, not evidence
of equivalent arbitrary terminal, write, worker or plugin behavior.

A third executed donor memory fixture exercised the original MemoryHandler
and FileMemoryBackend with an explicitly selected synthetic private
memory directory. The donor automatically loaded both existing note stores.
One exact synthetic add persisted to the selected Memory target; the other
User store stayed byte-identical. A fresh independent process and new
conversation with no tool registered then recalled the new note from
disk, without prior-chat replay. The previous conversation's five durable
rows remained unchanged. The original handler returned the complete
selected entries and the donor persisted raw note and tool-result content;
the original LocalAgentService path did not require a separate write
decision. Nero's scoped memory add requires an exact distinct owner
approval, physical revision-checked CAS, preserves a separate terminal
outcome and omits raw tool bodies from chat history. The fixture deliberately
uses an explicit original backend directory, not evidence of donor default
path equivalence. Raw synthetic donor memory evidence SHA-256:
723f988267483dfc5a180ad00ea1d2d5909a7f9f2e6d93fc31094ce0c888091c.
This does not establish arbitrary memory operations, silent learning or
complete original-runtime equivalence.



## Actual observed baseline at Nero 6cdd4ffe588a12d7d6dbc7f0dde935dc7ac12916

| Surface | Turn | Expected non-system messages | Actual | Prior transcript replay | Conditional answer |
|---|---:|---:|---:|---|---|
| Ordinary native text | 1 | 1 | 1 | match | match |
| Ordinary native text | 2 | 3 | 3 | match | match |
| Ordinary native text | 3 | 5 | 5 | match | match |
| Reviewed Agent | 1 | 1 | 1 | match | match |
| Reviewed Agent | 2 | 3 | 1 | **missing** | explicit missing marker |
| Reviewed Agent | 3 | 5 | 1 | **missing** | explicit missing marker |

Both surfaces preserved six durable visible rows and all prior row
identities/timestamps exactly. No other-session, other-profile or unreviewed
skill/project/memory canaries were sent. The mismatch is in replaying prior
visible conversation to the actual model transport, not whether the UI can
display saved history.

Source cause at this base: `host_reviewed_agent.rs::run_inner` initializes
only the optional separately reviewed attachment and new question;
`ScopedProvider::chat_completion` enforces exactly that single-turn shape
and permits only one reviewed aggregate `project_summary` tool. Ordinary
native text `native_chat.rs::prompt_history` already replays an isolated
bounded visible transcript. A safe correction must preserve the exact
selected session claim/revision, profile and destination checks, and never
automatically replay hidden one-turn attachment bodies or arbitrary prior
tool payloads. Existing approval boundaries are intentionally not disabled.

## Reproduce the corrected route and separate negative contract

The new tests are based on native core candidate
`1e7b46522d3f17b2eaf9bb718a0307a673984c6f`, whose new owner-reviewed
history path does not silently replay earlier turns in the old ordinary Agent
start. The source fixture uses the same conditional answer oracle and
durable/wire checks as the original red diagnostic. It adds a separate
explicit history review for each selected Agent turn (including the empty
first history), verifies the projected literal prior pairs, route,
destination, revision and current question, verifies no provider activity
before review, then performs one exact synthetic owner approval. The same
selected private profile and session are used across fresh native host
instances. No profile or unreviewed context is included. It verifies the
grant cannot be reused.

```sh
cargo test -p nero-server differential_owner_reviewed_history_replays_visible_source_oracle \
  --locked --offline -- --nocapture --test-threads=1
cargo test -p nero-server differential_historyless_opt_out_is_not_parity \
  --locked --offline -- --nocapture --test-threads=1
```

The first test is a normal (non-ignored) positive behavior gate: ordinary
text and explicitly owner-reviewed Agent must both report `[true,true,true]`
for three consecutive synthetic visible-history turns. Any missed history
or incorrect answer fails the test. The second is a normal **negative
scope contract**: the deliberately historyless old Agent start must still
omit prior turns and report `[true,false,false]`; the missed turns are
labelled `EXPECTED_OPT_OUT_HISTORYLESS_NOT_PARITY`, not counted as positive
parity observations. This preserves the no-implicit-replay policy; the
historyless behavior is not presented as a functioning contextual assistant.

The baseline red run predates this correction and was actually executed at
6cdd4ff. At that baseline the ignored diagnostic exited 101 (ordinary
`[true,true,true]`, Agent `[true,false,false]`) and existing focused tests
passed 15 with the red gate ignored. On the integrated native Rust source, the two normal diagnostic tests both
passed: ordinary chat [true,true,true], explicit owner-reviewed Agent
[true,true,true], and historyless opt-out [true,false,false]. The actual
loopback request ledger and durable-row checks established this narrow
behavioral correction. The original Python reference execution gap remains explicit. The unchanged
Rust donor has now been executed as documented above. The later native
desktop and web composer tests also verified exact owner-reviewed history
and a bounded project/portable-skill read workflow, not comprehensive
original runtime parity.

Further differentiated acceptance: actual fresh Nero process restart of the
same selected conversation, original provider/tool/gateway/plugin behavior,
explicit safe prior tool-message replay (if approved), broader original
read_file/terminal behavior versus the bounded scoped read workflow,
project instruction canaries, memory write consent, exact tool
id/args/result and final answer, retry/interruption/deny and compaction. Report each scenario's
real artifact and mismatch, not a total pass count or parity percentage.
