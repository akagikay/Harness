// Verify the provider menu rework: the popup is gone, the two-pane scaffold is
// in, the model detail is present, and nothing dead is left behind.
//
// A file, not a one-liner: PowerShell eats the quoting, and this project has
// corrupted source that way twice.
import fs from "node:fs";

let bad = 0;
const check = (label, n, want) => {
  const ok = want === "gone" ? n === 0 : n > 0;
  if (!ok) bad++;
  console.log(`  ${ok ? "PASS" : "FAIL"}  ${label}: ${n}`);
};
const count = (hay, needle) => (hay.match(new RegExp(needle.replace(/[.*+?^${}()|[\]\\-]/g, "\\$&"), "g")) || []).length;

const html = fs.readFileSync("src/web/static/index.html", "utf8");
const js = fs.readFileSync("src/web/static/app.js", "utf8");

console.log("=== the popup is gone ===");
check('id="provider-editor-card" (the popup element)', count(html, 'id="provider-editor-card"'), "gone");
check("renderProviderCatalogPicker (its list builder)", count(js, "renderProviderCatalogPicker"), "gone");
check("showAddProviderForm (its opener)", count(js, "showAddProviderForm"), "gone");
check("editCustomProvider (which opened it)", count(js, "editCustomProvider"), "gone");

console.log("=== the two-pane scaffold is in ===");
for (const id of [
  "provider-menu", "configured-providers-container", "provider-menu-col-detail",
  "provider-models-list", "provider-model-detail", "provider-add-card",
  "provider-model-caps", "provider-model-reasoning", "provider-model-ctx",
  "provider-model-output", "provider-detail-title", "provider-detail-in-use",
]) {
  check(`id="${id}"`, count(html, `id="${id}"`), "present");
}

console.log("=== the behaviour is wired ===");
check("selectProvider defined", count(js, "window.selectProvider = function"), "present");
check("showModelDetail defined", count(js, "window.showModelDetail = function"), "present");
check("renderProviderModels defined", count(js, "function renderProviderModels"), "present");
check("renderConfiguredProviders kept", count(js, "function renderConfiguredProviders"), "present");
check("saveSelectedProvider", count(js, "async function saveSelectedProvider"), "present");
check("saveNewProvider", count(js, "async function saveNewProvider"), "present");
check("edit -> select, not editCustomProvider", count(js, "case 'edit': selectProvider(id); break;"), "present");

console.log("=== the model detail is honest ===");
check("max output says the harness does not cap it", count(js, "not capped by the harness"), "present");
check("max ctx says 'not reported' when null", count(js, "not reported by the provider"), "present");
check("no invented max_output field", count(js, "max_output_tokens"), "gone");

console.log("=== the earlier UI removals survived ===");
check("the New Conversation button", count(html, 'id="btn-new-chat"'), "gone");
check("the Knowledge chip", count(html, "knowledge-chip-mini"), "gone");
check("switchProvider (the dead switch fn)", count(js, "window.switchProvider"), "gone");
check("the provider preset row", count(html, "preset-nvidia"), "gone");

console.log(bad === 0 ? "\nall provider-menu checks pass" : `\n${bad} PROBLEMS`);
process.exit(bad === 0 ? 0 : 1);