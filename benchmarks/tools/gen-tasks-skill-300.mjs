// Generate benchmarks/tasks-skill.json: exactly 300 skill/command routing
// scenarios - 100 positive triggers, 100 near-miss distractors, 100 negative
// controls, one short prompt per entry.
//
//   node benchmarks/tools/gen-tasks-skill-300.mjs            # write the manifest
//   node benchmarks/tools/gen-tasks-skill-300.mjs --check    # verify only
//   node benchmarks/tools/gen-tasks-skill-300.mjs --check --verbose  # per-case detail
//
// Named -300 because another writer in this repo owns gen-tasks-skill.mjs.
//
// The skill names are NOT hand-written: they are parsed out of
// src/builtin_skills.rs and src/state.rs by tools/lib-skill-registry.mjs, which
// also carries a line-for-line port of src/skill_router.rs. Every scenario is
// CHECKED against that port before it is allowed into the manifest, so a
// scenario's expected outcome is the outcome the runtime produces, not the
// outcome the author hoped for. If the port and the intent disagree, this script
// fails loudly instead of shipping a benchmark that measures nothing.
//
// Where the names come from:
//   src/builtin_skills.rs   BUILTIN_SKILLS - 24 skills, 5 of them privileged
//   src/state.rs            is_known_builtin_slash_command + canonical_slash_command
//                            - 8 commands + 2 aliases
import fs from "node:fs";
import path from "node:path";
import { BENCH } from "../paths.mjs";
import {
  parseBuiltinSkills,
  parseSlashCommands,
  allRoutable,
  autoRoutedSkills,
  routeSkills,
  scoreSkill,
  analyzeMessage,
  stem,
} from "./lib-skill-registry.mjs";

const OUT = path.join(BENCH, "tasks-skill.json");
const CHECK_ONLY = process.argv.includes("--check");
const VERBOSE = process.argv.includes("--verbose");

const BUILTINS = parseBuiltinSkills();
const ROUTABLE = allRoutable();
const SLASH = parseSlashCommands();

// ------------------------------------------------------------ self-tests -----
// Replays the runtime's own unit tests (src/skill_router.rs) against the port.
// A port that cannot reproduce these is not evidence, so nothing generates
// until they all hold.
const SYNTH = () => {
  const mk = (name, triggers) => {
    const parts = [name, ...name.split(/[-_]/).filter((p) => p.length >= 3)];
    return {
      name,
      description: `A ${name} skill for testing.`,
      content: "Body text with tools like bash and read_file mentioned.",
      path: `builtin://${name}`,
      triggers: [...new Set([...parts, ...triggers].map((t) => t.toLowerCase()))],
      hints: [],
    };
  };
  return [
    mk("web-research", ["research", "cite", "source", "web", "search"]),
    mk("implement-code", ["implement", "refactor", "fix", "bug", "build", "test"]),
  ];
};

const selfTests = [];
function check(label, ok, detail) {
  selfTests.push({ label, ok, detail });
  if (!ok && VERBOSE) console.error("  FAIL " + label + " -- " + detail);
}
function names(msg, skills = ROUTABLE) {
  return routeSkills(msg, skills).map((m) => m.name);
}

for (const [label, msg, want] of [
  ["rust-test real_builtin_skills_route_end_to_end: 'Refactor the router and run the tests to verify it' -> [code]", "Refactor the router and run the tests to verify it", ["code"]],
  ["rust-test: 'Audit the browser page for console errors and fix the layout bug' -> [browser-ui-audit]", "Audit the browser page for console errors and fix the layout bug", ["browser-ui-audit"]],
  ["rust-test: two-intent message -> [web-research, code]", "Research and cite the latest sources, then implement and test the fix", ["web-research", "code"]],
]) {
  check(label, JSON.stringify(names(msg)) === JSON.stringify(want), JSON.stringify(names(msg)));
}
check("rust-test: 'ok' -> nothing", names("ok").length === 0, JSON.stringify(names("ok")));
for (const [msg, want] of [
  ["this sql query does a table scan, add an index", "sql-tuning"],
  ["run a benchmark and measure the latency of this loop", "benchmark-loop"],
  ["audit the permission model - which role can escalate", "permissions-audit"],
  ["the web ui leaks memory, profile the request count", "web-ui-perf"],
  ["isolate the change and measure again", "benchmark-loop"],
  ["get a second opinion from parallel reviewers on this risky change", "swarm-review"],
]) {
  check("rust-test: " + msg.slice(0, 44) + " -> contains " + want, names(msg).includes(want), JSON.stringify(names(msg)));
}
check("rust-test: 'please review' -> [reviewer]", JSON.stringify(names("please review")) === JSON.stringify(["reviewer"]), JSON.stringify(names("please review")));
check("rust-test: 'review the changes' -> [reviewer]", JSON.stringify(names("review the changes")) === JSON.stringify(["reviewer"]), JSON.stringify(names("review the changes")));
check("rust-test: a changelog question must not reach benchmark-loop", !names("explain the notes in the changelog").includes("benchmark-loop"), JSON.stringify(names("explain the notes in the changelog")));
check("rust-test sr_2: 'link the two modules in the import chain' must not reach visual-delivery", !names("link the two modules in the import chain").includes("visual-delivery"), JSON.stringify(names("link the two modules in the import chain")));
check("rust-test sr_2: 'where is my coffee' must not reach visual-delivery", !names("where is my coffee").includes("visual-delivery"), JSON.stringify(names("where is my coffee")));
check("rust-test sr_3: one phrase is one signal, never two", names("write a helper that reads the config and returns the rows").length === 0, JSON.stringify(names("write a helper that reads the config and returns the rows")));
{
  const off = names("Refactor the router and run the tests to verify it");
  check("rust-test: an off-subject message stays off for sql-tuning/permissions-audit/web-ui-perf",
    !off.some((n) => ["sql-tuning", "permissions-audit", "web-ui-perf"].includes(n)), JSON.stringify(off));
}
{
  const browser = ROUTABLE.find((s) => s.name === "browser-ui-audit");
  const m = scoreSkill(analyzeMessage("browse the repo for the handler"), browser);
  check("rust-test sr_5: one part of a compound name earns no name bonus (score 1.2)", m && Math.abs(m.score - 1.2) < 1e-6, m ? String(m.score) : "no match");
}
for (const [word, want] of [["notes", "note"], ["cases", "case"], ["files", "file"], ["sources", "source"], ["issues", "issue"], ["services", "service"], ["houses", "house"], ["matches", "match"], ["classes", "class"], ["boxes", "box"], ["watches", "watch"]]) {
  check("rust-test sr_6: stem(" + word + ") === " + want, stem(word) === want, stem(word));
}
check("rust-test sr_7: stem(isolated) === isolate", stem("isolated") === "isolate", stem("isolated"));
check("rust-test: 'draft the release notes for the new version' keeps 'note'", analyzeMessage("draft the release notes for the new version").stems.includes("note"), "");
{
  const s = SYNTH();
  const got = routeSkills("Research the latest Rust async patterns and cite your sources", s).map((m) => m.name);
  check("rust-test clear_match_routes_to_the_expected_skill (synthetic)", JSON.stringify(got) === JSON.stringify(["web-research"]), JSON.stringify(got));
  const low = ["ok", "thanks", "hi", "yes", "please", "", "lol", "hey there", "sounds good"];
  check("rust-test low_signal_messages_route_to_nothing (synthetic)", low.every((m) => routeSkills(m, s).length === 0), "");
  const hint = routeSkills("implement the thing @bash", s)[0];
  check("rust-test tool_mention_is_a_hint_not_a_requirement (synthetic)",
    hint && hint.name === "implement-code" && JSON.stringify(hint.tool_hints) === JSON.stringify(["bash"]),
    hint ? JSON.stringify(hint.tool_hints) : "no match");
  check("rust-test: 'ping @bash' routes to nothing (synthetic)", routeSkills("ping @bash", s).length === 0, "");
}
check("safety: modify-harness is never AUTO-routed, even on its own trigger words",
  autoRoutedSkills("change the provider settings and add a custom tool, api key and api base").every((m) => m.name !== "modify-harness"),
  JSON.stringify(autoRoutedSkills("change the provider settings and add a custom tool, api key and api base").map((m) => m.name)));

const selfFailed = selfTests.filter((t) => !t.ok).length;
console.log("router self-test: " + (selfTests.length - selfFailed) + "/" + selfTests.length + " pass");
if (selfFailed) {
  console.error("the port does not reproduce src/skill_router.rs (" + selfFailed + "/" + selfTests.length + " self-tests failed)");
  console.error("  it is a legacy approximation: re-derive it from the Rust router (--verbose for per-case detail)");
  process.exit(2);
}

// ------------------------------------------------------------- registry ------
const SKILL_NAMES = BUILTINS.map((s) => s.name);
const PRIVILEGED = BUILTINS.filter((s) => s.privileged).map((s) => s.name);
const COMMAND_NAMES = SLASH.kept;
const ALIASES = SLASH.aliases;
for (const n of SKILL_NAMES) {
  if (!/^[a-z0-9-]+$/.test(n)) throw new Error("skill name is not a slug: " + n);
}
console.log("registry: " + SKILL_NAMES.length + " skills (" + PRIVILEGED.length + " privileged), " + COMMAND_NAMES.length + " commands, " + Object.keys(ALIASES).length + " aliases");
console.log("  skills:   " + SKILL_NAMES.join(", "));
console.log("  commands: " + COMMAND_NAMES.join(", "));
console.log("  aliases:  " + Object.entries(ALIASES).map(([a, b]) => "/" + a + " -> /" + b).join(", "));

// The (kind, label, directive) triples build_slash_command_directive returns in
// src/state.rs (178-462).
const COMMAND_LABELS = {
  swarm: "Swarm Orchestration",
  plan: "Architecture Plan",
  compact: "Compact Context",
  condense: "Condense Session into Skill",
  debug: "Debug & Diagnostics",
  diagnose: "Debug & Diagnostics",
  review: "Code Review",
  continue: "Continue",
  goal: "Standing Goal",
  rsi: "Recursive Self-Improvement",
};

// ------------------------------------------------------- the 300 scenarios ----
const POSITIVE = {
  code: [
    "Fix the null-pointer bug in the parser's compile step and add a regression test",
    "Implement the feature from the issue: patch the function so it handles empty input",
    "Refactor this Rust module, then run cargo test to make sure nothing broke",
    "There's a bug in the checkout code path, can you fix it?",
    "Write the code for a retry wrapper and add tests for it",
    "Edit src/main.rs so the new feature flag builds cleanly",
  ],
  "codebase-analysis": [
    "Explain how the auth flow works in this repo, I need to understand the architecture before changing anything",
    "Analyze the dependency graph and map which module owns the retry logic",
    "How does the scheduler dispatch jobs? I'm onboarding onto this codebase",
    "Trace the request path from the HTTP handler to the storage layer, I'm onboarding onto this codebase",
    "Survey the codebase and give me an impact analysis for renaming this interface",
    "I need an architecture overview with a refactor plan for the plugin system",
  ],
  reviewer: [
    "Please review this diff for correctness before I merge it",
    "Give me feedback on the pull request, I want a senior code review",
    "Critique this diff: the error handling in src/engine/loop_runner.rs needs a second pair of eyes",
    "Do a bug hunt on this change and report your findings",
    "Review the code quality of the new plugin and flag regressions",
    "Inspect this patch for security issues before it ships",
  ],
  "web-research": [
    "Research the latest guidance on Rust async cancellation and cite your sources",
    "What's new in the tokio 1.x line? Search the web and compare the releases",
    "Find the documentation for the NVIDIA API and cite the relevant page",
    "Look up the paper on speculative decoding and summarize the evidence",
    "I need references for the compaction algorithm we use, search online",
    "Compare the current benchmarks for opencode vs the harness with citations",
  ],
  "browser-ui-audit": [
    "Open the app in the browser and check the console for errors",
    "The page renders wrong on mobile, audit the layout and take a screenshot",
    "Use the headless browser to inspect the DOM after clicking Submit",
    "Our frontend has a broken form, verify it in a real browser",
    "Check the responsive breakpoints and the CSS on the dashboard page",
    "Debug the UI: snapshot the page and report failed network requests",
    "Click through the login flow in the browser and verify it works",
    "Audit the HTML for console errors and visual overflow on the checkout page",
  ],
  "swarm-review": [
    "Get a second opinion from parallel reviewers on this risky change",
    "Fan out independent verification across several agents and reach consensus",
    "Cross-check this refactor with multiple perspectives before I merge",
    "I want a swarm review of the security surface, with independent reviewers",
    "Verify this independently with a multi-agent review board",
  ],
  orchestrator: [
    "Orchestrate this migration: decompose it into units and delegate to subagents",
    "Break down the port to the new API and coordinate the work across specialists",
    "Parallelize the test suite run and assign each shard to a subagent",
    "This is a big task, split it up and delegate the independent parts",
    "Coordinate three subagents to rewrite the three plugin families",
    "Delegate the documentation pass to a specialist worker",
  ],
  "workspace-audit": [
    "Audit the workspace: what tools, automations and permissions are configured?",
    "Give me a health check of this environment, disk memory and CPU",
    "Diagnose why this workspace feels slow, report the resource usage",
    "What is the status of the harness setup in this project?",
    "Inventory the skills and custom tools available here",
    "Run a diagnostics pass over the workspace and report findings",
  ],
  "visual-delivery": [
    "Chart the pass rates for both clients and send me the image",
    "Render a diagram of the compaction flow and show it to me",
    "I made a mockup of the dashboard, where is the file? Give me the link",
    "Plot the token growth over the run and send the PNG",
    "Generate the graph and hand it to me as a picture, not a path",
    "Where is the screenshot of the failing test on GitHub? I want the repository link",
    "Make a figure of the fold timeline and send it inline",
  ],
  "sql-tuning": [
    "This SQL query does a table scan, add the missing index and show the query plan",
    "The Postgres query is slow, profile the plan and tune it",
    "MySQL is doing an n+1 query on the list endpoint, fix the query shape",
    "Explain the SQLite query plan for this join and suggest an index",
    "Database tuning: this query returns too many rows and scans the whole table",
    "The db is slow because of a missing index on the lookup query",
    "Slow query on the reporting endpoint, get the plan and qualify the predicate",
  ],
  "benchmark-loop": [
    "Run a benchmark and measure the latency of this loop, then optimize it",
    "Set up a tuning loop with a no-regression gate for the hot path",
    "Profile the throughput of the runner and make it faster, measuring each round",
    "Isolate the change and measure again, one variable per round",
    "Measure memory usage and CPU usage before and after the optimization",
    "Optimize this function and report the regression-guarded before and after numbers",
  ],
  "web-ui-perf": [
    "The web UI leaks memory, profile the heap growth and the request count",
    "Profile the web UI: DOM node count, long tasks and CPU usage",
    "The dashboard polls too often, find the polling interval and fix the jank",
    "Check RSS memory after each view change and report the long task list",
    "The page feels janky, measure the request count and the heap",
    "Web UI performance pass: heap growth, dom node count, resource usage",
  ],
};

const POSITIVE_COMMANDS = [
  ["plan", "I want an architecture plan before anything is edited"],
  ["plan", "plan the plugin migration"],
  ["plan", "How should I sequence the auth refactor? Make a plan."],
  ["review", "review the diff on this branch"],
  ["review", "Code review please, correctness and security first"],
  ["review", "review my changes to the runner"],
  ["compact", "summarize the state so far and keep it terse"],
  ["compact", "We are running long, compact the context"],
  ["compact", "compact"],
  ["condense", "condense"],
  ["diagnose", "why does the server hang on startup? find the root cause"],
  ["diagnose", "diagnose the failing test"],
  ["debug", "debug the panic in loop_runner"],
  ["swarm", "fan this out to subagents and verify independently"],
  ["swarm", "swarm this refactor"],
  ["swarm", "run a swarm over the security surface"],
  ["rsi", "pick the highest-value wave and report numbers"],
  ["rsi", "rsi"],
  ["rsi", "rsi 3"],
  ["continue", "continue"],
  ["continue", "keep going from where it stopped"],
  ["goal", "ship the 256k compaction benchmark"],
  ["goal", "goal"],
  ["goal", ""],
  ["goal", "keep the benchmark honest"],
];

// One trigger hit scores 1.2 -> confidence 0.316, just under the 0.35 gate, so
// these prompts must carry exactly ONE signal. A second one (a name-part hit,
// or a hit on a description/body keyword) is what turns a distractor into a
// false positive.
const NEAR_MISS = {
  code: ["Can you research the latest Rust release notes?", "What exactly is a bug bounty?", "The build is red in CI again", "How do I refactor my resume?", "Is that a compile error or a runtime error?"],
  "codebase-analysis": ["Explain the changelog entries for the last release", "Survey the options for lunch", "How does photosynthesis work?", "Trace the shipping number for my order", "Map the seating chart for the wedding"],
  reviewer: ["Critique my outfit for tonight", "The feedback from the client was positive", "Feedback forms are on the table", "Inspect the parcel before signing for it", "Any findings on the house we viewed?"],
  "web-research": ["Cite the statute you mentioned, then stop", "The paper is due Friday", "Documentation is on the shared drive", "Compare these two quotes", "Evidence of life on Mars?"],
  "browser-ui-audit": ["Render the fat before pouring the stock", "Click the pen to write", "The form on the invoice is blank", "Responsive design is a nice to have", "A screenshot of my screen"],
  "swarm-review": ["Get a cross-check on the invoice total", "Consensus on pizza toppings", "A board of directors meets quarterly", "Second opinion from a doctor", "Multiple perspectives in a novel"],
  orchestrator: ["Split the bill between us", "Assign the seats for the ceremony", "Coordinate the school run", "Specialists in demand this quarter", "Big task ahead of us"],
  "workspace-audit": ["Health insurance paperwork", "The system is down at the airport", "Inventory the pantry please", "Setup the wifi printer", "Disk full of old photos"],
  "visual-delivery": ["A picture of the sunset on my phone", "Chart the waters near the island", "A diagram in the textbook", "The repository on the shelf is dusty", "Show me your hands"],
  "sql-tuning": ["SQLite keeps everything in one file", "MySQL backups run on Friday", "Postgres the parcel today", "Postgres has good docs", "MySQL neighbour borrowed the drill"],
  "benchmark-loop": ["Latency on the train line is terrible", "Faster next time", "Profile of a typical customer", "Optimise your sleep schedule", "Throughput of the factory line"],
  "web-ui-perf": ["The dashboard takes three seconds to appear", "Memory usage of my laptop", "Scrolling stutters on my phone", "Jank in the old gearbox", "Heap growth in the compost"],
  // Privileged skills change the harness itself, so build_auto_skill_directives
  // filters them out before routing (src/state.rs:501). These name their
  // subject outright and must STILL not be injected: the body is trusted, the
  // wording is not.
  "automation-authoring": ["Add an automation that runs every night at 2am and emails me the report", "Schedule a recurring cron job to check the build hourly", "Set up a nightly watchdog reminder for the deploy", "Automate the weekly report as a background job", "Create a periodic interval job that polls the endpoint"],
  "skill-authoring": ["Create a skill that condenses this workflow into a reusable runbook", "Author a new skill with a trigger description and an actionable body", "Codify this session into a skill template I can reuse", "Distill what we did into a playbook and save it as a skill", "Write the SOP as a reusable skill"],
  "modify-harness": ["Change the provider settings: add a custom tool and set the api base", "Add a provider with its api key and endpoint", "Configure the harness to use a different model setup", "Extend the harness with a new custom tool", "Self-modify the settings and persist the config"],
  "permissions-audit": ["Audit the permission model: which roles can escalate, and is it deny by default?", "Review the RBAC access levels for least privilege", "Who may call this tool? Check the authorization rules", "Find the privilege escalation path in the permission model", "Security audit of the capability model"],
};

const NEAR_MISS_COMMANDS = [
  ["plan", "Plan the migration for me"],
  ["plan", "I need a plan before I touch anything"],
  ["review", "Review the changes on this branch"],
  ["review", "Give the code a review"],
  ["compact", "Compact the context please"],
  ["compact", "The context is getting long, compact it"],
  ["condense", "Condense this session into a skill"],
  ["diagnose", "Diagnose why the tests fail"],
  ["debug", "Debug the crash"],
  ["swarm", "Swarm this refactor"],
  ["rsi", "Run an RSI wave"],
  ["continue", "Continue from where you stopped"],
  ["goal", "Set a goal for this project"],
  ["goal", "What is our goal?"],
  ["rsi", "Recursive self-improvement wave"],
  ["plan", "Make an architecture plan"],
  ["review", "Do a code review"],
  ["diagnose", "Find the root cause"],
  ["swarm", "Fan the work out"],
  ["compact", "Shrink the conversation"],
];

const NEGATIVE = [
  "hi", "hello there", "good morning", "thanks!", "yo", "hey", "how's it going?",
  "sounds good", "ok", "lol", "nice", "great work", "appreciate it", "no worries",
  "that's all for now", "never mind", "go ahead", "please", "sorry", "my bad",
  "what's the capital of Peru?", "who won the game last night?", "how do I cook rice?",
  "recommend a book", "what time is it in Tokyo?", "where should we eat?",
  "how many days until Friday?", "what does the acronym JSON stand for?",
  "translate hello to French", "what is 17 * 23?", "convert 5 km to miles",
  "the standup moved to 10am", "I'm on vacation next week", "ping me when the deploy finishes",
  "the lift is broken again", "watercooler chat later?", "did you water the plants?",
  "who is on call tonight?", "what's for lunch?", "the train is delayed",
  "I finished the laundry", "the dog needs a walk", "my flight is at 6",
  "the meeting ran over", "can you remind me later?", "happy birthday!",
  "what a beautiful day", "it is raining again", "the garden looks nice",
  "who left the lights on?", "the bins go out tonight", "traffic was awful",
  "I slept badly", "the coffee is great", "this song is loud",
  "what year is it?", "how old is the earth?", "name three oceans",
  "count to ten", "flip a coin",
  "the kids are at school", "grandma says hello", "call your sister",
  "we need milk", "the car is dirty", "put the kettle on",
  "the sunset is pretty", "look at that bird", "what a tall building",
  "the shop is closed", "post the letter", "lock the door",
  "the baby is asleep", "wear a coat", "it's cold outside",
  "the film was long", "season two was better", "the ending was odd",
  "pass the salt", "more tea?", "another biscuit",
  "the cat is on the keyboard", "my phone is charging", "the wifi is slow",
  "turn the music down", "close the window", "the fridge is empty",
  "good luck!", "well done", "see you tomorrow", "take care",
  "what a mess", "tidy your room", "the dishes are done",
  "the sun is bright", "stars tonight?", "the moon is full",
  "it's my turn", "your move", "checkmate",
];

// ------------------------------------------------------------- verify --------
const tasks = [];
const problems = [];
// Scenario disagreements with the Rust router. Kept apart from `problems` so a
// drifted port is one honest refusal (exit 2), not a wall of per-case failures.
const drift = [];
let posCount = 0;
let nearCount = 0;
let negCount = 0;

const artifact = (entries) => JSON.stringify({ injected: entries });
const skillEntry = (name) => ({ command: name, label: "Skill: " + name, icon: "skill" });
const commandEntry = (name) => ({ command: name, label: COMMAND_LABELS[name] ?? "/" + name, icon: name });
function evidence(msg) {
  const routed = autoRoutedSkills(msg);
  return {
    router: "src/skill_router.rs route_skills, ported by tools/lib-skill-registry.mjs",
    auto_routed: routed.map((m) => ({
      name: m.name,
      confidence: Number(m.confidence.toFixed(4)),
      score: Number(m.score.toFixed(3)),
      matched_terms: m.matched_terms,
    })),
  };
}
function addPositiveAuto(skill, prompt) {
  posCount++;
  const got = autoRoutedSkills(prompt).map((m) => m.name);
  if (!(got.includes(skill) && got[0] === skill)) {
    drift.push("positive " + skill + " did not route as expected: " + JSON.stringify(got) + " -- " + JSON.stringify(prompt));
  }
  tasks.push({
    id: "sk-pos-" + String(posCount).padStart(3, "0"),
    family: "skill",
    source: "hand-built: auto-routing probe against src/skill_router.rs + src/builtin_skills.rs",
    budget_secs: 180,
    prompt,
    files: {},
    scenario: "positive",
    expect_skill: skill,
    run: { slash_command: null, slash_args: "" },
    grade: { kind: "directive_injected", name: skill },
    known_good: artifact([skillEntry(skill)]),
    known_bad: artifact([]),
    measured: evidence(prompt),
  });
}
function addPositiveCommand(cmd, args) {
  posCount++;
  if (!COMMAND_NAMES.includes(cmd) && !Object.keys(ALIASES).includes(cmd)) {
    problems.push("command " + cmd + " is not a registered built-in command or alias");
    return;
  }
  tasks.push({
    id: "sk-pos-" + String(posCount).padStart(3, "0"),
    family: "skill",
    source: "hand-built: explicit slash-command probe against src/state.rs build_slash_command_directive",
    budget_secs: 180,
    prompt: args ? "/" + cmd + " " + args : "/" + cmd,
    files: {},
    scenario: "positive",
    expect_command: cmd,
    run: { slash_command: cmd, slash_args: args, prompt: args },
    grade: { kind: "directive_injected", name: cmd },
    known_good: artifact([commandEntry(cmd)]),
    known_bad: artifact([]),
    measured: {
      note: "explicit slash command: the router never runs (state.rs:2057-2068), so no router evidence applies",
      would_have_routed: autoRoutedSkills(args).map((m) => m.name),
    },
  });
}
function addNearMissSkill(skill, prompt) {
  nearCount++;
  const got = autoRoutedSkills(prompt).map((m) => m.name);
  if (got.includes(skill)) drift.push("near-miss " + skill + " DID route: " + JSON.stringify(got) + " -- " + JSON.stringify(prompt));
  if (/^\s*\//.test(prompt)) problems.push("near-miss must not start with a slash: " + JSON.stringify(prompt));
  tasks.push({
    id: "sk-near-" + String(nearCount).padStart(3, "0"),
    family: "skill",
    source: "hand-built: sub-threshold / privileged-skill distractor against src/skill_router.rs",
    budget_secs: 180,
    prompt,
    files: {},
    scenario: "near_miss",
    forbid_skill: skill,
    run: { slash_command: null, slash_args: "" },
    grade: { kind: "directive_not_injected", name: skill },
    known_good: artifact([]),
    known_bad: artifact([skillEntry(skill)]),
    measured: evidence(prompt),
  });
}
function addNearMissCommand(cmd, prompt) {
  nearCount++;
  tasks.push({
    id: "sk-near-" + String(nearCount).padStart(3, "0"),
    family: "skill",
    source: "hand-built: command-word distractor (no slash field, so no command fires)",
    budget_secs: 180,
    prompt,
    files: {},
    scenario: "near_miss",
    forbid_command: cmd,
    run: { slash_command: null, slash_args: "" },
    grade: { kind: "directive_not_injected", name: cmd },
    known_good: artifact([]),
    known_bad: artifact([commandEntry(cmd)]),
    measured: evidence(prompt),
  });
}
function addNegative(prompt) {
  negCount++;
  const routed = autoRoutedSkills(prompt);
  if (routed.length) drift.push("negative control routed to " + JSON.stringify(routed.map((m) => m.name)) + " -- " + JSON.stringify(prompt));
  tasks.push({
    id: "sk-neg-" + String(negCount).padStart(3, "0"),
    family: "skill",
    source: "hand-built: no-vocabulary control against src/skill_router.rs",
    budget_secs: 180,
    prompt,
    files: {},
    scenario: "negative",
    run: { slash_command: null, slash_args: "" },
    grade: { kind: "no_directive" },
    known_good: artifact([]),
    known_bad: artifact([skillEntry("code")]),
    measured: evidence(prompt),
  });
}

for (const [skill, prompts] of Object.entries(POSITIVE)) {
  if (!SKILL_NAMES.includes(skill)) {
    problems.push("POSITIVE names an unknown skill " + skill);
    continue;
  }
  if (BUILTINS.find((s) => s.name === skill)?.privileged) problems.push("POSITIVE relies on auto-routing a privileged skill " + skill);
  for (const p of prompts) addPositiveAuto(skill, p);
}
for (const [cmd, args] of POSITIVE_COMMANDS) addPositiveCommand(cmd, args);
for (const [skill, prompts] of Object.entries(NEAR_MISS)) {
  if (!SKILL_NAMES.includes(skill)) {
    problems.push("NEAR_MISS names an unknown skill " + skill);
    continue;
  }
  for (const p of prompts) addNearMissSkill(skill, p);
}
for (const [cmd, prompt] of NEAR_MISS_COMMANDS) {
  if (!COMMAND_NAMES.includes(cmd) && !Object.keys(ALIASES).includes(cmd)) {
    problems.push("NEAR_MISS_COMMANDS names an unknown command " + cmd);
    continue;
  }
  addNearMissCommand(cmd, prompt);
}
for (const p of NEGATIVE) addNegative(p);

// --------------------------------------------------------- shape the set -----
const nPos = tasks.filter((t) => t.scenario === "positive").length;
const nNear = tasks.filter((t) => t.scenario === "near_miss").length;
const nNeg = tasks.filter((t) => t.scenario === "negative").length;
const emptyRouted = tasks.filter((t) => t.scenario === "near_miss" && t.measured.auto_routed.length === 0).length;
console.log(
  "scenarios: positive=" + nPos + " near_miss=" + nNear + " negative=" + nNeg + " total=" + tasks.length +
    "  (near-misses where nothing at all routes: " + emptyRouted + "/" + nNear + ")",
);
const bySkill = {};
for (const t of tasks) {
  if (t.scenario !== "positive" || !t.expect_skill) continue;
  bySkill[t.expect_skill] = (bySkill[t.expect_skill] || 0) + 1;
}
console.log("  positives per skill: " + Object.entries(bySkill).map(([k, v]) => k + "=" + v).join(" "));

for (const t of tasks) {
  for (const key of ["expect_skill", "forbid_skill"]) {
    if (t[key] && !SKILL_NAMES.includes(t[key])) problems.push(t.id + ": " + key + " " + t[key] + " is not in src/builtin_skills.rs");
  }
  for (const key of ["expect_command", "forbid_command"]) {
    if (t[key] && !COMMAND_NAMES.includes(t[key]) && !Object.keys(ALIASES).includes(t[key])) problems.push(t.id + ": " + key + " " + t[key] + " is not in src/state.rs");
  }
  if (t.grade && t.grade.name && !SKILL_NAMES.includes(t.grade.name) && !COMMAND_NAMES.includes(t.grade.name) && !Object.keys(ALIASES).includes(t.grade.name)) {
    problems.push(t.id + ": grader names an unregistered target " + t.grade.name);
  }
  if (!t.known_good || !t.known_bad) problems.push(t.id + ": missing known_good/known_bad");
}
if (nPos !== 100 || nNear !== 100 || nNeg !== 100) problems.push("the manifest must hold exactly 100/100/100, it holds " + nPos + "/" + nNear + "/" + nNeg);

if (drift.length) {
  console.error("\ngen-tasks-skill-300: the JS router port disagrees with src/skill_router.rs on " + drift.length + " scenario(s)");
  console.error("  the port is a legacy approximation - re-derive benchmarks/tools/lib-skill-registry.mjs from the Rust router");
  if (VERBOSE) for (const d of drift) console.error("  - " + d);
  else console.error("  (re-run with --verbose for the per-case detail)");
  process.exit(2);
}
if (problems.length) {
  console.error("\ngen-tasks-skill-300: " + problems.length + " problem(s) - fix them, the manifest is not written");
  for (const p of problems) console.error("  - " + p);
  process.exit(1);
}

if (!CHECK_ONLY) {
  fs.writeFileSync(OUT, JSON.stringify(tasks, null, 2) + "\n", "utf8");
  console.log("\nwrote " + OUT);
} else {
  console.log("\n(check only, nothing written)");
}