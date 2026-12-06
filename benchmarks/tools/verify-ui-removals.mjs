// Verify the two UI removals, and that what survives still works.
//
// A FILE rather than a one-liner, because PowerShell eats the quoting inside
// `node -e` and this project has corrupted source that way before.
import fs from "node:fs";

const read = (p) => fs.readFileSync(p, "utf8");
const html = read("src/web/static/index.html");
const js = read("src/web/static/app.js");
const css = read("src/web/static/style.css");

let bad = 0;
const check = (label, n) => {
  const ok = n === 0;
  if (!ok) bad++;
  console.log(`  ${ok ? "PASS" : "FAIL"}  ${label}: ${n}`);
};

// 1. The button is gone from the HTML.
check("btn-new-chat in index.html", (html.match(/btn-new-chat/g) || []).length);
check("btnNewChat handle in app.js", (js.match(/btnNewChat/g) || []).length);
check("New Conversation <button> in html", (html.match(/<button[^>]*>[^<]*New Conversation/s) || []).length);
check("sidebar-actions <div> in html", (html.match(/<div class="sidebar-actions">/g) || []).length);
check(".btn-new-chat rule in css", (css.match(/\.btn-new-chat/g) || []).length);

// 2. The Knowledge chip is gone.
check("knowledge-chip-mini in html/js/css",
  (html.match(/knowledge-chip-mini/g) || []).length +
  (js.match(/knowledge-chip-mini/g) || []).length +
  (css.match(/knowledge-chip-mini/g) || []).length);
check("the word Knowledge as a chip label",
  (html.match(/>Knowledge</g) || []).length);

// 3. What must SURVIVE: the + buttons that replace it, and Ctrl+N.
console.log("\n  what still creates a conversation:");
for (const id of ["btn-new-project-folder", "btn-add-conversation"]) {
  const n = (html.match(new RegExp(`id="${id}"`, "g")) || []).length;
  console.log(`    ${id}: ${n} in html`);
  if (n !== 1) bad++;
}
const ctrlN = /ctrlKey \|\| e\.metaKey\) && e\.key\.toLowerCase\(\) === 'n'/.test(js);
console.log(`    Ctrl+N handler: ${ctrlN ? "present" : "MISSING"}`);
if (!ctrlN) bad++;
const palette = (js.match(/title: 'New Conversation'/g) || []).length;
console.log(`    command-palette "New Conversation": ${palette} entries`);
if (palette < 1) bad++;

// 4. The capability itself: startNewConversation is still reachable.
const snc = (js.match(/function startNewConversation/g) || []).length;
console.log(`    startNewConversation defined: ${snc}`);
if (snc !== 1) bad++;

console.log(bad === 0 ? "\nall removal checks pass" : `\n${bad} PROBLEMS`);
process.exit(bad === 0 ? 0 : 1);