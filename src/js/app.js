"use strict";
const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const $ = (id) => document.getElementById(id);
const esc = (s) => String(s).replace(/[&<>"]/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" }[c]));
const store = {
  get(k, d) { try { const v = localStorage.getItem(k); return v === null ? d : v; } catch { return d; } },
  set(k, v) { try { localStorage.setItem(k, v); } catch {} },
};
const STATUS_AR = { waiting: "في الانتظار", expanding: "جاري قراءة القائمة", downloading: "جاري التحميل", paused: "متوقف مؤقتاً", done: "تم التحميل 🏆", error: "فشل" };
const FORM_IDS = ["ftype", "quality", "container", "codec", "audioFormat", "audioBitrate", "imgFormat", "imgQuality", "cookies", "parallel"];

function toast(msg, ms = 6000) {
  const t = $("toast");
  t.textContent = msg; t.hidden = false;
  clearTimeout(toast.t);
  if (ms) toast.t = setTimeout(() => (t.hidden = true), ms);
}

// ===================== الصفحات والتنقل =====================
function go(p) {
  if (document.body.dataset.page === p) return;
  document.body.dataset.page = p;
  document.querySelectorAll(".page").forEach((s) => s.classList.toggle("on", s.id === "p-" + p));
  document.querySelectorAll(".nb").forEach((b) => b.classList.toggle("on", b.dataset.p === p));
  document.body.classList.remove("flash"); void document.body.offsetWidth; document.body.classList.add("flash");
  setTimeout(() => document.body.classList.remove("flash"), 1000);
  if (p === "settings") loadSettings();
}
document.querySelectorAll(".nb").forEach((b) => (b.onclick = () => go(b.dataset.p)));

// ===================== نوع الملف يتحكم في باقي الخيارات =====================
function optDisable(sel, values) {
  for (const o of sel.options) o.disabled = values.includes(o.value);
  if (sel.selectedOptions[0]?.disabled) sel.value = [...sel.options].find((o) => !o.disabled)?.value;
}
function applyType() {
  const t = $("ftype").value;
  document.querySelectorAll("[data-t]").forEach((l) => {
    const on = l.dataset.t === "*" || l.dataset.t.split(" ").includes(t);
    l.classList.toggle("na", !on);
    l.querySelectorAll("select,input").forEach((i) => (i.disabled = !on));
  });
  // قواعد داخلية: WebM مع H.264/H.265 مش ممكن، والصيغ بدون فقد ملهاش bitrate
  optDisable($("container"), ["h264", "h265"].includes($("codec").value) ? ["webm"] : []);
  optDisable($("codec"), $("container").value === "webm" ? ["h264", "h265"] : []);
  const lossless = ["best", "flac", "wav"].includes($("audioFormat").value);
  $("audioBitrate").closest(".field").classList.toggle("na", t !== "audio" || lossless);
  $("audioBitrate").disabled = lossless;
  const keep = ["original", "png"].includes($("imgFormat").value);
  $("imgQuality").closest(".field").classList.toggle("na", t !== "image" || keep);
  $("imgQuality").disabled = keep;
  $("hint").textContent = {
    video: "فيديو: بيتحمّل بأفضل جودة لحد اللي اخترته ويتدمج بالصيغة والكودك المحددين.",
    audio: "صوت: بيتحمّل الصوت بس ويتحوّل للصيغة المطلوبة.",
    image: "صورة: رابط مباشر لصورة، وتقدر تحوّلها لـ PNG/JPG/WebP أثناء التحميل.",
    file: "ملف: تحميل مباشر مع استئناف تلقائي (ألعاب، برامج، ZIP، RAR…).",
    auto: "تلقائي: لو الرابط ملف يتحمّل مباشرة، ولو صفحة فيديو يتحمّل بإعدادات الفيديو.",
  }[t];
}
FORM_IDS.concat(["playlist"]).forEach((id) => ($(id).onchange = () => { applyType(); changed(); }));

function formState() {
  const f = { playlist: $("playlist").checked };
  FORM_IDS.forEach((id) => (f[id] = $(id).value));
  return f;
}
function setForm(f) {
  if (!f) return;
  FORM_IDS.forEach((id) => { if (f[id] !== undefined && [...$(id).options].some((o) => o.value === String(f[id]))) $(id).value = f[id]; });
  $("playlist").checked = !!f.playlist;
  applyType();
}
function snapshotOpts() {
  const f = formState();
  return { ftype: f.ftype, quality: f.quality, container: f.container, codec: f.codec, audioFormat: f.audioFormat, audioBitrate: f.audioBitrate,
    imgFormat: f.imgFormat, imgQuality: parseInt(f.imgQuality, 10), cookies: f.cookies, playlist: false };
}

// ===================== قائمة التحميل =====================
let items = [], nextId = 1, workers = 0;
const rows = new Map();

function mkItem(url, extra = {}) {
  return { id: nextId++, url, title: "", folder: "", index: 0, status: "waiting", pct: 0, line: "", err: "", fresh: false, opts: snapshotOpts(), ...extra };
}
async function addFromText(text) {
  const found = [...new Set(text.match(/https?:\/\/[^\s"'<>]+/g) || [])];
  const f = formState();
  const expand = f.playlist && ["video", "audio", "auto"].includes(f.ftype);
  let added = 0;
  for (const url of found) {
    if (items.some((i) => i.url === url && !["done", "error"].includes(i.status))) continue;
    added++;
    if (!expand) { items.push(mkItem(url)); continue; }
    const ph = mkItem(url, { status: "expanding", title: "جاري قراءة القائمة…" });
    items.push(ph);
    expandItem(ph);
  }
  draw(); changed();
  return added;
}
async function expandItem(ph) {
  try {
    const info = await invoke("expand_playlist", { url: ph.url, cookies: ph.opts.cookies });
    const at = items.indexOf(ph);
    if (at < 0) return;
    if (!info.entries.length) { ph.status = "waiting"; ph.title = ""; }
    else {
      const folder = info.title || "";
      const list = info.entries.map((e, i) => mkItem(e.url, { title: e.title, folder, index: i + 1, opts: ph.opts }));
      items.splice(at, 1, ...list);
      toast(`تم تفكيك القائمة «${folder}» إلى ${list.length} فيديو منفصل.`);
    }
  } catch (e) { ph.status = "waiting"; ph.title = ""; }
  draw(); changed(); startQueue();
}

async function worker() {
  workers++;
  try {
    for (;;) {
      const it = items.find((i) => i.status === "waiting");
      if (!it) break;
      it.status = "downloading"; it.err = ""; draw();
      try {
        await invoke("download", { id: it.id, opts: { ...it.opts, url: it.url, folder: it.folder, index: it.index, fresh: it.fresh } });
        it.status = "done"; it.pct = 100; it.fresh = false;
        toast("🎉 ألف مبروك! تم تحميل: " + (it.title || it.url).slice(0, 60), 4000);
      } catch (e) {
        if (String(e) === "paused") it.status = "paused";
        else { it.status = "error"; it.err = String(e); }
      }
      draw(); changed();
    }
  } finally { workers--; }
}
function startQueue() {
  const n = parseInt($("parallel").value, 10) || 10;
  while (workers < n && items.some((i) => i.status === "waiting")) worker();
}

let drawQ = false;
function draw() {
  if (drawQ) return;
  drawQ = true;
  setTimeout(() => { drawQ = false; paint(); }, 150);
}
function paint() {
  const box = $("list");
  if (!items.length) { rows.clear(); box.innerHTML = '<div class="empty">لسه مفيش روابط في القائمة. الصق روابطك هنا أو اسحب ملف .txt للبدء!</div>'; return; }
  box.querySelector(".empty")?.remove();
  const ids = new Set(items.map((i) => i.id));
  for (const [id, el] of rows) if (!ids.has(id)) { el.remove(); rows.delete(id); }
  items.forEach((it, idx) => {
    let el = rows.get(it.id);
    if (!el) {
      el = document.createElement("div"); el.className = "item";
      el.innerHTML = '<div class="top"><div class="url"></div><div class="btns"></div></div><div class="bar"><div></div></div><div class="meta"><span class="st"></span><span class="line"></span></div>';
      rows.set(it.id, el);
    }
    if (box.children[idx] !== el) box.insertBefore(el, box.children[idx] || null);
    const pct = Math.max(0, Math.min(100, it.pct || 0));
    el.querySelector(".url").innerHTML = (it.title ? esc(it.title) + "<small>" : "<small>") + esc(it.url) + "</small>" + (it.folder ? ` <small>📁 ${esc(it.folder)}</small>` : "");
    el.querySelector(".bar>div").style.width = pct + "%";
    const st = el.querySelector(".st");
    st.textContent = `${STATUS_AR[it.status]} — ${pct.toFixed(1)}%`;
    st.className = "st " + (it.status === "done" ? "st-done" : it.status === "error" ? "st-error" : "");
    el.querySelector(".line").textContent = it.status === "error" ? it.err : it.line || "";
    let b = "";
    if (it.status === "downloading") b += `<button class="ghost small" data-a="pause">إيقاف مؤقت</button>`;
    if (it.status === "paused" || it.status === "error") b += `<button class="small" data-a="resume">${it.status === "error" ? "إعادة المحاولة" : "استئناف"}</button>`;
    b += ` <button class="ghost small" data-a="del">حذف</button>`;
    const bt = el.querySelector(".btns");
    if (bt.dataset.k !== b) { bt.innerHTML = b; bt.dataset.k = b; }
    bt.onclick = (e) => { const a = e.target.dataset.a; if (a) itemAction(it.id, a); };
  });
}
function itemAction(id, a) {
  const it = items.find((i) => i.id === id);
  if (!it) return;
  if (a === "pause") invoke("pause", { id });
  if (a === "resume") { it.status = "waiting"; startQueue(); }
  if (a === "del") { invoke("pause", { id }); items = items.filter((i) => i.id !== id); }
  draw(); changed();
}
listen("progress", (e) => {
  const p = e.payload, it = items.find((i) => i.id === p.id);
  if (!it) return;
  if (p.percent !== null && p.percent !== undefined) it.pct = p.percent;
  it.line = p.line;
  const m = /Destination:\s*(.+)$/.exec(p.line);
  if (m && !it.title) it.title = m[1].split(/[\\/]/).pop();
  draw(); changed(true);
});

// ===================== الجلسات (حفظ / فتح / تلقائي) =====================
const snapshot = () => ({ app: "kemet-download", version: 2, savedAt: new Date().toISOString(), form: formState(), items: items.filter((i) => i.status !== "expanding").map(({ id, url, title, folder, index, status, pct, opts, err }) => ({ id, url, title, folder, index, status, pct, opts, err })) });
let saveT = 0, lastSave = 0;
function changed(soft) {
  if (!$("auto").checked) return;
  const now = Date.now();
  clearTimeout(saveT);
  saveT = setTimeout(() => { lastSave = Date.now(); invoke("autosave_write", { json: JSON.stringify(snapshot()) }).catch(() => {}); }, soft && now - lastSave < 3000 ? 3000 : 800);
}
function restore(data, mode) { // mode: resume | fresh | keep
  if (!data || !Array.isArray(data.items)) throw new Error("ملف الجلسة غير صالح");
  items.forEach((i) => i.status === "downloading" && invoke("pause", { id: i.id }));
  setForm(data.form);
  items = data.items.map((i) => ({ line: "", err: "", fresh: false, folder: "", index: 0, title: "", ...i, id: nextId++,
    status: i.status === "done" || i.status === "error" ? i.status : mode === "keep" ? "paused" : "waiting",
    pct: mode === "fresh" && i.status !== "done" ? 0 : i.pct, fresh: mode === "fresh" && i.status !== "done" }));
  rows.clear(); $("list").innerHTML = "";
  draw();
  if (mode !== "keep") startQueue();
}
const unfinished = (d) => (d?.items || []).filter((i) => i.status !== "done").length;
$("saveSession").onclick = async () => {
  try { const p = await invoke("save_session", { json: JSON.stringify(snapshot()) }); if (p) toast("💾 اتحفظت الجلسة: " + p); } catch (e) { toast("فشل الحفظ: " + e); }
};
$("openSession").onclick = async () => {
  try {
    const t = await invoke("open_session"); if (!t) return;
    const d = JSON.parse(t); const n = unfinished(d);
    restore(d, "keep");
    showResume(d, `تم فتح الجلسة: ${n} تحميل لسه ما اكتملش. الإعدادات رجعت زي ما كانت.`);
  } catch (e) { toast("تعذر فتح الجلسة: " + e); }
};
function showResume(d, text) {
  const n = unfinished(d); if (!n) { $("resumeBox").hidden = true; return; }
  $("resumeText").textContent = text;
  $("resumeBox").hidden = false;
  $("resumeBtn").onclick = () => { items.forEach((i) => ["paused", "error"].includes(i.status) && (i.status = "waiting")); $("resumeBox").hidden = true; startQueue(); draw(); };
  $("freshBtn").onclick = () => { items.forEach((i) => { if (i.status !== "done") { i.status = "waiting"; i.pct = 0; i.fresh = true; } }); $("resumeBox").hidden = true; startQueue(); draw(); };
  $("resumeNo").onclick = () => ($("resumeBox").hidden = true);
}
$("auto").checked = store.get("kemet.auto", "1") === "1";
$("auto").onchange = () => { store.set("kemet.auto", $("auto").checked ? "1" : "0"); changed(); };

// ===================== أزرار الصفحة الرئيسية =====================
$("start").onclick = async () => {
  const n = await addFromText($("urls").value);
  if (n) $("urls").value = "";
  startQueue();
};
$("resumeAll").onclick = () => { items.forEach((i) => ["paused", "error"].includes(i.status) && (i.status = "waiting")); startQueue(); draw(); changed(); };
$("pauseAll").onclick = () => {
  items.forEach((i) => { if (i.status === "waiting") i.status = "paused"; if (i.status === "downloading") invoke("pause", { id: i.id }); });
  draw(); changed();
};
$("clearDone").onclick = () => { items = items.filter((i) => i.status !== "done"); draw(); changed(); };
$("openFolder").onclick = () => invoke("open_folder").catch((e) => toast(String(e)));
$("importTxt").onclick = async () => {
  try { const f = await invoke("pick_text_file"); if (f) { const n = await addFromText(f.text); $("log").textContent = `تمت إضافة ${n} رابط من ${f.name}.`; startQueue(); } } catch (e) { toast(String(e)); }
};
$("update").onclick = () => { go("settings"); $("engInstall").click(); };
$("urls").addEventListener("keydown", (e) => { if (e.ctrlKey && e.key === "Enter") $("start").click(); });

// ===================== التحويلات =====================
const KIND = {
  video: "mp4 mkv webm mov avi flv wmv m4v ts mpg 3gp ogv gif mts m2ts vob asf divx f4v",
  audio: "mp3 wav flac aac m4a ogg opus wma aiff ac3 mka mp2 amr ape wv au caf",
  image: "png jpg webp bmp tiff gif ico tga avif jxl ppm pgm pnm dds exr",
};
const kindOf = (ext) => Object.keys(KIND).filter((k) => KIND[k].split(" ").includes(ext));
let cfiles = [], cid = 1, cRunning = 0;
const tcache = new Map();
const fmtSize = (b) => (b > 1e9 ? (b / 1e9).toFixed(2) + " GB" : b > 1e6 ? (b / 1e6).toFixed(1) + " MB" : Math.max(1, Math.round(b / 1e3)) + " KB");

async function targetsOf(ext) {
  if (!tcache.has(ext)) tcache.set(ext, await invoke("convert_targets", { ext }).catch(() => []));
  return tcache.get(ext);
}
async function addConvFiles(infos) {
  for (const f of infos) {
    if (cfiles.some((c) => c.path === f.path)) continue;
    const targets = await targetsOf(f.ext);
    cfiles.push({ id: cid++, ...f, targets, target: "", status: "idle", pct: 0, line: "" });
  }
  const miss = cfiles.filter((c) => !c.targets.length).length;
  if (miss) toast(`${miss} ملف صيغته غير مدعومة للتحويل.`);
  buildBulk(); drawConv();
}
function buildBulk() {
  const m = new Map();
  cfiles.forEach((c) => c.targets.forEach((t) => { if (t.available && !m.has(t.id)) m.set(t.id, t); }));
  const sel = $("cBulk"); sel.innerHTML = '<option value="">—</option>' + [...m.values()].map((t) => `<option value="${t.id}">${esc(t.label)} (${esc(t.group)})</option>`).join("");
}
$("cBulk").onchange = (e) => { cfiles.forEach((c) => { if (c.targets.some((t) => t.id === e.target.value && t.available) && c.status !== "running") c.target = e.target.value; }); drawConv(); };
function targetOptions(c) {
  let h = '<option value="">اختار الصيغة…</option>', g = "";
  for (const t of c.targets) {
    if (t.group !== g) { if (g) h += "</optgroup>"; g = t.group; h += `<optgroup label="${esc(g)}">`; }
    const note = !t.available ? ` — يحتاج ${t.missing.map((m) => m.name).join("، ")}` : t.steps.length > 1 ? ` — ${t.steps.length} خطوات` : "";
    h += `<option value="${t.id}" ${t.available ? "" : "disabled"} ${c.target === t.id ? "selected" : ""}>${esc(t.label)}${esc(note)}</option>`;
  }
  return h + (g ? "</optgroup>" : "");
}
function drawConv() {
  const box = $("clist");
  if (!cfiles.length) { box.innerHTML = '<div class="empty">لسه مفيش ملفات. اضغط «اختار ملفات» أو اسحبها هنا.</div>'; updateConvOpts(); return; }
  box.innerHTML = cfiles.map((c) => `<div class="item" data-id="${c.id}">
    <div class="crow"><div class="url">${esc(c.name)}<span class="ext">${esc(c.ext.toUpperCase() || "؟")}</span> <small>${fmtSize(c.size)}</small></div>
      <select data-a="target" ${c.status === "running" ? "disabled" : ""}>${c.targets.length ? targetOptions(c) : '<option value="">غير مدعوم</option>'}</select>
      <span>${c.status === "running" ? '<button class="ghost small" data-a="cancel">إلغاء</button>' : ""} <button class="ghost small" data-a="del">حذف</button></span></div>
    <div class="bar"><div style="width:${c.pct}%"></div></div>
    <div class="meta"><span class="${c.status === "done" ? "st-done" : c.status === "error" ? "st-error" : ""}">${{ idle: "جاهز", running: "جاري التحويل " + c.pct.toFixed(0) + "%", done: "تم ✔", error: "فشل" }[c.status]}</span><span class="line">${esc(c.line)}</span></div></div>`).join("");
  updateConvOpts();
}
$("clist").onchange = (e) => { const c = cfiles.find((x) => x.id == e.target.closest(".item")?.dataset.id); if (c && e.target.dataset.a === "target") { c.target = e.target.value; updateConvOpts(); } };
$("clist").onclick = (e) => {
  const a = e.target.dataset.a, c = cfiles.find((x) => x.id == e.target.closest(".item")?.dataset.id);
  if (!c) return;
  if (a === "cancel") invoke("convert_cancel", { id: c.id });
  if (a === "del") { invoke("convert_cancel", { id: c.id }); cfiles = cfiles.filter((x) => x !== c); buildBulk(); drawConv(); }
};
function updateConvOpts() {
  const kinds = new Set();
  cfiles.forEach((c) => { const t = c.targets.find((x) => x.id === c.target); if (t) kindOf(t.ext).forEach((k) => kinds.add(k)); });
  document.querySelectorAll("[data-c]").forEach((l) => {
    const on = l.dataset.c.split(" ").some((k) => kinds.has(k));
    l.classList.toggle("na", !on); l.querySelectorAll("select").forEach((s) => (s.disabled = !on));
  });
}
const convOpts = () => ({ vcodec: $("vcodec").value, crf: +$("crf").value, height: +$("height").value, abitrate: +$("abitrate").value, iq: +$("iq").value, resize: +$("resize").value });
async function convWorker() {
  cRunning++;
  try {
    for (;;) {
      const c = cfiles.find((x) => x.status === "queued");
      if (!c) break;
      c.status = "running"; c.pct = 0; c.line = ""; drawConv();
      try { const out = await invoke("convert", { id: c.id, path: c.path, target: c.target, opts: convOpts() }); c.status = "done"; c.pct = 100; c.line = out; }
      catch (e) { c.status = "error"; c.line = String(e) === "cancelled" ? "اتلغى" : String(e); }
      drawConv();
    }
  } finally { cRunning--; }
}
$("cStart").onclick = () => {
  const todo = cfiles.filter((c) => c.target && ["idle", "error", "done"].includes(c.status));
  if (!todo.length) return toast("اختار صيغة التحويل لملف واحد على الأقل.");
  todo.forEach((c) => (c.status = "queued"));
  for (let i = 0; i < 2; i++) convWorker();
};
$("cPick").onclick = async () => { try { await addConvFiles(await invoke("pick_convert_files")); } catch (e) { toast(String(e)); } };
$("cOpen").onclick = () => invoke("open_converted").catch((e) => toast(String(e)));
$("cClear").onclick = () => { cfiles.forEach((c) => invoke("convert_cancel", { id: c.id })); cfiles = []; buildBulk(); drawConv(); };
listen("conv-progress", (e) => {
  const c = cfiles.find((x) => x.id === e.payload.id); if (!c) return;
  if (e.payload.percent != null) c.pct = e.payload.percent;
  c.line = e.payload.line;
  const el = $("clist").querySelector(`[data-id="${c.id}"]`);
  if (el) { el.querySelector(".bar>div").style.width = c.pct + "%"; el.querySelector(".line").textContent = c.line; el.querySelector(".meta span").textContent = "جاري التحويل " + c.pct.toFixed(0) + "%"; }
});

// ===================== سحب وإفلات الملفات =====================
listen("tauri://drag-enter", () => document.body.classList.add("dragging"));
listen("tauri://drag-leave", () => document.body.classList.remove("dragging"));
listen("tauri://drag-drop", async (e) => {
  document.body.classList.remove("dragging");
  const paths = e.payload.paths || [];
  if (document.body.dataset.page === "conv") return addConvFiles(await invoke("file_info", { paths }));
  let n = 0;
  for (const p of paths) if (/\.(txt|kemet)$/i.test(p)) {
    const t = await invoke("read_text_file", { path: p }).catch(() => "");
    if (/\.kemet$/i.test(p)) { try { const d = JSON.parse(t); restore(d, "keep"); showResume(d, "تم فتح الجلسة."); } catch { toast("ملف الجلسة غير صالح"); } }
    else n += await addFromText(t);
  }
  if (n) { toast(`تمت إضافة ${n} رابط من الملف.`); startQueue(); }
  else if (!paths.some((p) => /\.(txt|kemet)$/i.test(p))) toast("لتحويل الملفات افتح صفحة «التحويلات» ثم اسحبها.");
});

// ===================== الإعدادات =====================
async function loadSettings() {
  try {
    const s = await invoke("get_settings");
    $("dirPath").textContent = s.downloadDir; $("ver").textContent = s.version; $("dirReset").dataset.def = s.defaultDir;
    const tools = await invoke("tools_status");
    $("tools").innerHTML = tools.map((t) => `<div class="tool"><span>${t.found ? "✅" : "⬜"} ${esc(t.name)}</span>${t.found ? `<span class="get">${esc(t.path)}</span>` : t.builtin ? '<span class="get">يتثبت بزر التحديث</span>' : `<span class="get">${esc(t.get || "")}</span>`}</div>`).join("");
  } catch (e) { toast(String(e)); }
}
async function pickDir(target) {
  const p = await invoke("pick_folder"); if (!p) return;
  await invoke("set_download_dir", { path: p }).catch((e) => toast(String(e)));
  if (target) $(target).textContent = p; loadSettings();
}
$("dirChange").onclick = () => pickDir("dirPath");
$("dirReset").onclick = async () => { await invoke("set_download_dir", { path: $("dirReset").dataset.def }).catch((e) => toast(String(e))); loadSettings(); };
$("dirOpen").onclick = () => $("openFolder").click();
$("engInstall").onclick = async () => {
  $("engInstall").disabled = true; $("engLog").textContent = "جاري التجهيز…";
  try { $("engLog").textContent = await invoke("update_engine"); } catch (e) { $("engLog").textContent = "❌ " + e; }
  $("engInstall").disabled = false; loadSettings();
};
listen("engine-log", (e) => { $("engLog").textContent = e.payload.line + (e.payload.percent != null ? `  (${e.payload.percent.toFixed(0)}%)` : ""); });

// ===================== الإقلاع =====================
(async function init() {
  applyType(); paint(); drawConv();
  try {
    const s = await invoke("get_settings");
    if (store.get("kemet.setup", "") !== "1") {
      $("setupPath").textContent = s.downloadDir;
      $("setupChange").onclick = async () => { const p = await invoke("pick_folder"); if (p) { await invoke("set_download_dir", { path: p }); $("setupPath").textContent = p; } };
      $("setupOk").onclick = () => { store.set("kemet.setup", "1"); $("setup").close(); };
      $("setup").showModal();
    }
    const t = await invoke("autosave_read");
    if (t) {
      const d = JSON.parse(t);
      if (unfinished(d)) { restore(d, "keep"); showResume(d, `عندك ${unfinished(d)} تحميل لسه ما اكتملش من آخر مرة. تكمّل من حيث وقفت؟`); }
    }
  } catch (e) { /* أول تشغيل */ }
})();
