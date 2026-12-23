(() => {
  "use strict";

  const $ = (id) => document.getElementById(id);
  const CATEGORY_COLORS = {
    Images: "#6c5ce7",
    Videos: "#e17055",
    Audio: "#00a8a8",
    Documents: "#2d8cff",
    Archives: "#e0a100",
    Other: "#8395a7",
  };
  const CATEGORY_ICONS = {
    Images: "image",
    Videos: "video",
    Audio: "audio",
    Documents: "file",
    Archives: "archive",
    Other: "file",
  };
  const PAGE_SIZE = 8;
  const MAX_REVIEW_GROUPS = 50;
  const MAX_REVIEW_FILES = 5000;

  const state = {
    config: null,
    appState: { status: "idle" },
    result: null,
    scanPaths: [],
    currentView: "setup",
    returnView: "overview",
    keep: new Map(),
    page: 1,
    search: "",
    category: "all",
    sort: "savings",
    cleanupPlans: [],
    previewPath: null,
    pollTimer: null,
    deleting: false,
  };

  function escapeHtml(value) {
    return String(value ?? "").replace(/[&<>"']/g, (character) => ({
      "&": "&amp;",
      "<": "&lt;",
      ">": "&gt;",
      '"': "&quot;",
      "'": "&#039;",
    })[character]);
  }

  function icon(name, className = "") {
    return `<svg${className ? ` class="${escapeHtml(className)}"` : ""} aria-hidden="true"><use href="#i-${escapeHtml(name)}"/></svg>`;
  }

  function formatNumber(value) {
    return new Intl.NumberFormat(undefined, { maximumFractionDigits: 0 }).format(value || 0);
  }

  function formatBytes(value, precision) {
    const bytes = Number(value) || 0;
    if (bytes === 0) return "0 B";
    const units = ["B", "KB", "MB", "GB", "TB", "PB"];
    const index = Math.min(Math.floor(Math.log(Math.abs(bytes)) / Math.log(1024)), units.length - 1);
    const amount = bytes / (1024 ** index);
    const digits = precision ?? (index === 0 || amount >= 100 ? 0 : amount >= 10 ? 1 : 2);
    return `${amount.toFixed(digits)} ${units[index]}`;
  }

  function formatDate(timestamp) {
    if (!timestamp) return "Unknown date";
    return new Date(timestamp * 1000).toLocaleDateString(undefined, {
      year: "numeric",
      month: "short",
      day: "numeric",
    });
  }

  function baseName(path) {
    const parts = String(path).split(/[\\/]/).filter(Boolean);
    return parts.length ? parts[parts.length - 1] : String(path);
  }

  function parentPath(path) {
    const normalized = String(path).replace(/[\\/]+$/, "");
    const index = Math.max(normalized.lastIndexOf("/"), normalized.lastIndexOf("\\"));
    const parent = index > 0 ? normalized.slice(0, index) : normalized.slice(0, index + 1);
    return /^[A-Za-z]:$/.test(parent) ? `${parent}\\` : parent;
  }

  function categoryIcon(category) {
    return CATEGORY_ICONS[category] || "file";
  }

  function categoryStyle(category) {
    const color = CATEGORY_COLORS[category] || CATEGORY_COLORS.Other;
    return `color:${color};background:${color}16`;
  }

  async function api(path, options = {}) {
    const method = options.method || "GET";
    const headers = { ...(options.headers || {}) };
    if (method !== "GET") {
      headers["Content-Type"] = "application/json";
      headers["X-DupeScope-Token"] = state.config?.csrfToken || "";
    }
    const response = await fetch(path, { ...options, method, headers });
    const contentType = response.headers.get("Content-Type") || "";
    const data = contentType.includes("application/json") ? await response.json() : {};
    if (!response.ok) throw new Error(data.error || `Request failed (${response.status}).`);
    return data;
  }

  function showSetupError(message = "") {
    $("setup-error").textContent = message;
    $("setup-error").hidden = !message;
  }

  function showToast(title, message = "", type = "success") {
    const toast = document.createElement("div");
    toast.className = `toast${type === "error" ? " error" : ""}`;
    toast.innerHTML = `${icon(type === "error" ? "alert" : "check")}<div><strong>${escapeHtml(title)}</strong>${message ? `<p>${escapeHtml(message)}</p>` : ""}</div>`;
    $("toast-region").appendChild(toast);
    window.setTimeout(() => toast.remove(), type === "error" ? 8000 : 5000);
  }

  const VIEW_DETAILS = {
    setup: ["YOUR LOCAL WORKSPACE", "Let’s clear some space."],
    progress: ["SMART SCAN", "Analyzing your files…"],
    overview: ["DASHBOARD OVERVIEW", "Your storage, at a glance."],
    duplicates: ["REVIEW & RECLAIM", "Choose what to keep."],
    locations: ["STORAGE MAP", "See where space is used."],
  };

  function showView(name) {
    if (["overview", "duplicates", "locations"].includes(name) && !state.result) name = "setup";
    const viewChanged = state.currentView !== name;
    state.currentView = name;
    const viewIds = {
      setup: "setup-view",
      progress: "progress-view",
      overview: "results-view",
      duplicates: "duplicates-view",
      locations: "locations-view",
    };
    Object.entries(viewIds).forEach(([viewName, id]) => { $(id).hidden = viewName !== name; });
    document.querySelectorAll(".nav-item[data-view]").forEach((button) => {
      button.classList.toggle("active", button.dataset.view === name);
      button.disabled = !state.result;
    });
    const details = VIEW_DETAILS[name] || VIEW_DETAILS.setup;
    $("page-eyebrow").textContent = details[0];
    $("page-title").textContent = name === "setup" && state.result ? "Start another scan." : details[1];
    const newScanButton = $("new-scan-button");
    newScanButton.hidden = !state.result || name === "progress";
    newScanButton.innerHTML = name === "setup"
      ? `${icon("arrow")}Back to results`
      : `${icon("plus")}New scan`;
    if (name === "duplicates") renderGroups();
    if (name === "locations") renderLocations();
    if (viewChanged) window.scrollTo({ top: 0, behavior: "smooth" });
  }

  function renderPathChips() {
    $("path-chips").innerHTML = state.scanPaths.map((path, index) => `
      <div class="path-chip">${icon("folder")}<span title="${escapeHtml(path)}">${escapeHtml(path)}</span>
        <button data-remove-path="${index}" aria-label="Remove ${escapeHtml(path)}">${icon("x")}</button>
      </div>`).join("");
    const operationActive = ["discovering", "hashing"].includes(state.appState.status) || state.deleting;
    $("start-scan-button").disabled = state.scanPaths.length === 0 || !state.config?.csrfToken || operationActive;
  }

  function isAbsolutePath(path) {
    return path.startsWith("/") || path.startsWith("~/") || path === "~" || /^[A-Za-z]:[\\/]/.test(path) || path.startsWith("\\\\");
  }

  function addPath(value) {
    let path = String(value || "").trim();
    showSetupError();
    if (!path) return;
    if (path === "~" || path.startsWith("~/")) {
      if (!state.config?.home) {
        showSetupError("Your home folder is not available yet. Try again in a moment.");
        return;
      }
      path = path === "~" ? state.config.home : `${state.config.home}${path.slice(1)}`;
    }
    if (!isAbsolutePath(path)) {
      showSetupError("Use an absolute folder path, such as /home/you/Pictures.");
      return;
    }
    if (path.length > 1) path = path.replace(/[\\/]+$/, "");
    if (state.scanPaths.includes(path)) {
      showSetupError("That folder is already in the scan list.");
      return;
    }
    state.scanPaths.push(path);
    $("path-input").value = "";
    renderPathChips();
  }

  function renderSuggestions() {
    const suggestions = state.config?.suggestions || [];
    $("suggestions").hidden = suggestions.length === 0;
    $("suggestion-list").innerHTML = suggestions.map((path) =>
      `<button class="suggestion-chip" data-suggestion="${escapeHtml(path)}">+ ${escapeHtml(baseName(path))}</button>`
    ).join("");
  }

  function updateProgress(progress = {}) {
    const percent = Math.max(0, Math.min(100, Number(progress.percent) || 0));
    const indeterminate = Boolean(progress.indeterminate);
    $("progress-track").classList.toggle("indeterminate", indeterminate);
    $("progress-bar").style.width = `${percent}%`;
    $("progress-percent").textContent = indeterminate ? "Scanning" : `${Math.round(percent)}%`;
    $("progress-message").textContent = progress.message || "Analyzing files…";
    if (progress.phase === "discovering") {
      $("progress-count").textContent = `${formatNumber(progress.scanned)} files discovered`;
    } else if (progress.total !== undefined) {
      $("progress-count").textContent = `${formatNumber(progress.processed)} / ${formatNumber(progress.total)} checked`;
    } else {
      $("progress-count").textContent = "";
    }
    $("progress-current").hidden = !progress.currentPath;
    $("progress-current").textContent = progress.currentPath || "";
    $("progress-current").title = progress.currentPath || "";
  }

  function schedulePoll(delay = 650) {
    window.clearTimeout(state.pollTimer);
    state.pollTimer = window.setTimeout(pollState, delay);
  }

  async function pollState() {
    try {
      const appState = await api("/api/state");
      handleAppState(appState);
    } catch (error) {
      $("progress-message").textContent = "Connection interrupted; retrying…";
      schedulePoll(1800);
    }
  }

  function handleAppState(appState) {
    state.appState = appState;
    const status = appState.status;
    if (status === "discovering" || status === "hashing") {
      showView("progress");
      updateProgress(appState.progress);
      schedulePoll();
      return;
    }
    window.clearTimeout(state.pollTimer);
    if (status === "complete" && appState.result) {
      state.result = appState.result;
      state.scanPaths = [...appState.result.roots];
      initializeKeepSelections();
      renderAll();
      renderPathChips();
      showView(state.currentView === "progress" || state.currentView === "setup" ? "overview" : state.currentView);
      return;
    }
    if (status === "error") {
      state.result = null;
      showView("setup");
      showSetupError(appState.error || "The scan could not be completed.");
      return;
    }
    if (status === "cancelled") {
      state.result = null;
      showView("setup");
      showToast("Scan cancelled", "No files were changed.", "error");
      return;
    }
    showView("setup");
  }

  function initializeKeepSelections() {
    if (!state.result) return;
    const activeGroups = new Set(state.result.groups.map((group) => group.id));
    for (const key of state.keep.keys()) {
      if (!activeGroups.has(key)) state.keep.delete(key);
    }
    for (const group of state.result.groups) {
      const paths = group.files.map((file) => file.path);
      if (!paths.includes(state.keep.get(group.id))) state.keep.set(group.id, paths[0]);
    }
  }

  function renderAll() {
    if (!state.result) return;
    const result = state.result;
    $("nav-duplicate-count").textContent = formatNumber(result.duplicateGroups);
    $("stat-total-bytes").textContent = formatBytes(result.totalBytes);
    $("stat-total-bytes").title = `${formatNumber(result.totalBytes)} bytes`;
    $("stat-total-files").textContent = formatNumber(result.totalFiles);
    $("stat-root-count").textContent = formatNumber(result.roots.length);
    $("stat-duplicate-files").textContent = formatNumber(result.duplicateFiles);
    $("stat-group-count").textContent = formatNumber(result.duplicateGroups);
    $("stat-savings").textContent = formatBytes(result.reclaimableBytes);
    $("stat-savings").title = `${formatNumber(result.reclaimableBytes)} bytes`;
    $("stat-redundant-files").textContent = formatNumber(result.redundantFiles);
    $("stat-duplicate-bytes").textContent = formatBytes(result.duplicateBytes);
    $("scan-roots-label").textContent = result.roots.join("  •  ");
    $("scan-roots-label").title = result.roots.join("\n");
    const errors = $("scan-errors");
    errors.hidden = !result.errorCount;
    if (result.errorCount) {
      errors.textContent = `${formatNumber(result.errorCount)} files could not be read during the scan. The first ${result.errors.length} errors: ${result.errors.map((item) => `${item.path} (${item.error})`).join("; ")}`;
    }
    renderTypeChart();
    renderLocationPreview();
    renderLocations();
    renderTopGroups();
    populateCategoryFilter();
    renderGroups();
  }

  function renderTypeChart() {
    const types = state.result.byType.filter((item) => item.totalBytes > 0);
    const total = state.result.totalBytes;
    $("donut-value").textContent = formatBytes(total);
    if (!types.length || !total) {
      $("type-donut").style.background = "#eeedf3";
      $("type-legend").innerHTML = "<p class='empty-inline'>No file data to chart.</p>";
      return;
    }
    let angle = 0;
    const segments = types.map((item) => {
      const start = angle;
      angle += (item.totalBytes / total) * 360;
      const color = CATEGORY_COLORS[item.category] || item.color || CATEGORY_COLORS.Other;
      return `${color} ${start.toFixed(2)}deg ${angle.toFixed(2)}deg`;
    });
    $("type-donut").style.background = `conic-gradient(${segments.join(",")})`;
    $("type-legend").innerHTML = types.map((item) => {
      const color = CATEGORY_COLORS[item.category] || item.color || CATEGORY_COLORS.Other;
      const percentage = total ? (item.totalBytes / total) * 100 : 0;
      return `<div class="legend-row"><div class="legend-name"><span style="background:${color}"></span><strong>${escapeHtml(item.category)}</strong></div><div class="legend-value"><strong>${escapeHtml(formatBytes(item.totalBytes))}</strong><span>${percentage.toFixed(1)}% · ${formatNumber(item.fileCount)} files</span></div></div>`;
    }).join("");
  }

  function locationRows() {
    const rows = new Map(state.result.locations.map((location) => [location.path, {
      ...location,
      calculatedDuplicateBytes: 0,
      calculatedSavings: 0,
    }]));
    for (const group of state.result.groups) {
      const keep = state.keep.get(group.id);
      for (const file of group.files) {
        const row = rows.get(parentPath(file.path));
        if (!row) continue;
        row.calculatedDuplicateBytes += file.size;
        if (file.path !== keep) row.calculatedSavings += file.size;
      }
    }
    return [...rows.values()].sort((a, b) => b.totalBytes - a.totalBytes || a.path.localeCompare(b.path));
  }

  function renderLocationPreview() {
    const locations = locationRows().slice(0, 5);
    const maximum = Math.max(...locations.map((item) => item.totalBytes), 1);
    $("location-preview").innerHTML = locations.length ? locations.map((location) => `
      <div class="location-row">
        <div class="location-row-head"><span class="location-row-icon">${icon("folder")}</span><div class="location-row-name"><strong title="${escapeHtml(location.path)}">${escapeHtml(baseName(location.path))}</strong><span title="${escapeHtml(location.path)}">${escapeHtml(location.path)}</span></div><span class="location-row-size">${escapeHtml(formatBytes(location.totalBytes))}</span></div>
        <div class="location-bar"><span style="width:${(location.totalBytes / maximum) * 100}%"></span></div>
      </div>`).join("") : "<p class='empty-inline'>No locations to show.</p>";
  }

  function renderLocations() {
    if (!state.result) return;
    $("location-roots").innerHTML = state.result.roots.map((root) =>
      `<div class="root-chip">${icon("folder")}<span title="${escapeHtml(root)}">${escapeHtml(root)}</span></div>`
    ).join("");
    const locations = locationRows();
    $("locations-body").innerHTML = locations.length ? locations.map((location) => `
      <tr><td><div class="table-location">${icon("folder")}<span title="${escapeHtml(location.path)}">${escapeHtml(location.path)}</span></div></td><td>${formatNumber(location.fileCount)}</td><td><strong>${escapeHtml(formatBytes(location.totalBytes))}</strong></td><td class="duplicate-cell">${escapeHtml(formatBytes(location.calculatedDuplicateBytes))}</td><td class="savings-cell">${escapeHtml(formatBytes(location.calculatedSavings))}</td></tr>`
    ).join("") : "<tr><td colspan='5'>No location data is available.</td></tr>";
  }

  function renderTopGroups() {
    const groups = state.result.groups.slice(0, 3);
    $("top-groups").innerHTML = groups.length ? groups.map((group) => `
      <button class="top-group" data-open-group="${escapeHtml(group.id)}">
        <div class="top-group-top"><span style="${categoryStyle(group.category)}">${icon(categoryIcon(group.category))}</span><strong title="${escapeHtml(group.files[0].path)}">${escapeHtml(group.files[0].name)}</strong></div>
        <p>${group.copyCount} copies · ${escapeHtml(formatBytes(group.size))} each</p>
        <div class="top-group-saving"><span>Save ${escapeHtml(formatBytes(group.reclaimableBytes))}</span>${icon("arrow")}</div>
      </button>`).join("") : `<div class="empty-inline">${icon("check")} No duplicate groups found. This scan is clean.</div>`;
  }

  function populateCategoryFilter() {
    const select = $("category-filter");
    const categories = [...new Set(state.result.groups.map((group) => group.category))].sort();
    if (!categories.includes(state.category)) state.category = "all";
    select.innerHTML = `<option value="all">All file types</option>${categories.map((category) =>
      `<option value="${escapeHtml(category)}">${escapeHtml(category)}</option>`
    ).join("")}`;
    select.value = state.category;
  }

  function filteredGroups() {
    const query = state.search.trim().toLowerCase();
    const groups = state.result.groups.filter((group) => {
      if (state.category !== "all" && group.category !== state.category) return false;
      if (!query) return true;
      return group.files.some((file) => `${file.name} ${file.path}`.toLowerCase().includes(query))
        || group.checksum.toLowerCase().includes(query);
    });
    return groups.sort((a, b) => {
      if (state.sort === "size") return b.size - a.size || b.reclaimableBytes - a.reclaimableBytes;
      if (state.sort === "copies") return b.copyCount - a.copyCount || b.reclaimableBytes - a.reclaimableBytes;
      if (state.sort === "name") return a.files[0].name.localeCompare(b.files[0].name);
      return b.reclaimableBytes - a.reclaimableBytes || b.size - a.size;
    });
  }

  function renderGroup(group) {
    const keep = state.keep.get(group.id) || group.files[0].path;
    const keepFile = group.files.find((file) => file.path === keep) || group.files[0];
    const files = group.files.map((file) => {
      const isKeep = file.path === keep;
      return `<div class="file-row${isKeep ? " is-keep" : ""}">
        <input class="keep-radio" type="radio" name="keep-${escapeHtml(group.id)}" data-keep-group="${escapeHtml(group.id)}" value="${escapeHtml(file.path)}" aria-label="Keep ${escapeHtml(file.path)}" ${isKeep ? "checked" : ""}>
        <span class="file-icon">${icon(categoryIcon(file.category))}</span>
        <div class="file-details"><div class="file-name-line"><strong title="${escapeHtml(file.name)}">${escapeHtml(file.name)}</strong><span class="keep-label">KEEP</span></div><span class="file-path" title="${escapeHtml(file.path)}">${escapeHtml(file.path)}</span><div class="file-meta"><span>${escapeHtml(formatBytes(file.size))}</span><span>Modified ${escapeHtml(formatDate(file.modified))}</span><span>${escapeHtml(file.extension.toUpperCase())}</span></div></div>
        <div class="file-actions"><button class="button secondary preview-button" data-preview-path="${escapeHtml(file.path)}">${icon("eye")}Preview</button></div>
      </div>`;
    }).join("");
    return `<article class="group-card" data-group-card="${escapeHtml(group.id)}">
      <header class="group-header"><span class="group-type-icon" style="${categoryStyle(group.category)}">${icon(categoryIcon(group.category))}</span><div class="group-title"><h3 title="${escapeHtml(group.files.map((file) => file.name).join(", "))}">${escapeHtml(group.files[0].name)}</h3><p>${group.copyCount} identical ${escapeHtml(group.category.toLowerCase())} files · ${escapeHtml(formatBytes(group.size))} each</p></div><span class="group-checksum" title="SHA-256: ${escapeHtml(group.checksum)}">${icon("hash")}${escapeHtml(group.checksum.slice(0, 12))}…</span><div class="group-saving"><strong>${escapeHtml(formatBytes(group.reclaimableBytes))}</strong><span>potential savings</span></div></header>
      <div class="file-list">${files}</div>
      <footer class="group-footer"><p><strong>${group.copyCount - 1} ${group.copyCount - 1 === 1 ? "file" : "files"}</strong> will be removed. <strong>${escapeHtml(keepFile.name)}</strong> stays.</p><button class="button clean-group-button" data-clean-group="${escapeHtml(group.id)}">${icon("trash")}Review cleanup</button></footer>
    </article>`;
  }

  function renderGroups() {
    if (!state.result || state.currentView !== "duplicates") return;
    const groups = filteredGroups();
    const totalPages = Math.max(1, Math.ceil(groups.length / PAGE_SIZE));
    state.page = Math.min(Math.max(1, state.page), totalPages);
    const start = (state.page - 1) * PAGE_SIZE;
    const pageGroups = groups.slice(start, start + PAGE_SIZE);
    $("groups-list").innerHTML = pageGroups.map(renderGroup).join("");
    $("groups-result-count").textContent = groups.length
      ? `Showing ${start + 1}–${Math.min(start + PAGE_SIZE, groups.length)} of ${formatNumber(groups.length)} groups`
      : "0 groups";
    const empty = $("groups-empty");
    empty.hidden = groups.length > 0;
    if (!groups.length) {
      const noDuplicates = state.result.duplicateGroups === 0;
      empty.querySelector("h3").textContent = noDuplicates ? "No duplicates remain" : "No matching groups";
      empty.querySelector("p").textContent = noDuplicates ? "This scan is clean. There is nothing to remove." : "Try a different search or file-type filter.";
      $("clear-filters-button").hidden = noDuplicates;
    }
    $("pagination").hidden = groups.length <= PAGE_SIZE;
    $("page-info").textContent = `Page ${state.page} of ${totalPages}`;
    $("previous-page").disabled = state.page <= 1;
    $("next-page").disabled = state.page >= totalPages;
    $("review-all-button").disabled = groups.length === 0;
    $("review-all-button").innerHTML = `${icon("check")}Review filtered (${formatNumber(groups.length)})`;
  }

  function findGroup(groupId) {
    return state.result?.groups.find((group) => group.id === groupId);
  }

  function findFile(path) {
    for (const group of state.result?.groups || []) {
      const file = group.files.find((item) => item.path === path);
      if (file) return { file, group };
    }
    return null;
  }

  function openGroup(groupId) {
    const group = findGroup(groupId);
    if (!group) return;
    state.search = "";
    state.category = "all";
    state.sort = "savings";
    $("group-search").value = "";
    $("category-filter").value = "all";
    $("group-sort").value = "savings";
    const index = filteredGroups().findIndex((item) => item.id === groupId);
    state.page = Math.floor(index / PAGE_SIZE) + 1;
    showView("duplicates");
    window.setTimeout(() => {
      const card = document.querySelector(`[data-group-card="${CSS.escape(groupId)}"]`);
      card?.scrollIntoView({ behavior: "smooth", block: "center" });
    }, 80);
  }

  function previewUrl(path) {
    const query = new URLSearchParams({ path, token: state.config?.csrfToken || "" });
    return `/api/preview?${query.toString()}`;
  }

  function previewUnavailable(message) {
    $("preview-content").innerHTML = `<div class="preview-unavailable">${icon("eye")}<h3>Preview unavailable</h3><p>${escapeHtml(message)}</p></div>`;
  }

  async function openPreview(path) {
    const match = findFile(path);
    if (!match) {
      showToast("Preview unavailable", "This file is no longer in the latest results.", "error");
      return;
    }
    const { file, group } = match;
    state.previewPath = path;
    $("preview-title").textContent = file.name;
    $("preview-title").title = file.name;
    $("preview-path").textContent = file.path;
    $("preview-path").title = file.path;
    $("preview-metadata").innerHTML = `<span>Type <strong>${escapeHtml(file.category)}</strong></span><span>Size <strong>${escapeHtml(formatBytes(file.size))}</strong></span><span>Modified <strong>${escapeHtml(formatDate(file.modified))}</strong></span><span>SHA-256 <strong title="${escapeHtml(group.checksum)}">${escapeHtml(group.checksum.slice(0, 16))}…</strong></span>`;
    $("preview-content").innerHTML = "<div class='preview-loading'>Loading preview…</div>";
    $("preview-modal").hidden = false;
    document.body.style.overflow = "hidden";
    const url = previewUrl(path);

    if (file.preview === "image") {
      $("preview-content").innerHTML = `<img src="${escapeHtml(url)}" alt="Preview of ${escapeHtml(file.name)}">`;
      $("preview-content").querySelector("img").addEventListener("error", () => previewUnavailable("The image could not be loaded. It may have changed since the scan."));
    } else if (file.preview === "video") {
      $("preview-content").innerHTML = `<video controls preload="metadata" src="${escapeHtml(url)}">Your browser cannot play this video.</video>`;
    } else if (file.preview === "audio") {
      $("preview-content").innerHTML = `<audio controls preload="metadata" src="${escapeHtml(url)}">Your browser cannot play this audio.</audio>`;
    } else if (file.preview === "pdf") {
      $("preview-content").innerHTML = `<iframe src="${escapeHtml(url)}" title="Preview of ${escapeHtml(file.name)}"></iframe>`;
    } else if (file.preview === "text") {
      try {
        const response = await fetch(url);
        if (!response.ok) {
          const data = await response.json();
          throw new Error(data.error || "The text file could not be loaded.");
        }
        const text = await response.text();
        if (state.previewPath !== path) return;
        const truncated = response.headers.get("X-Preview-Truncated") === "true";
        $("preview-content").innerHTML = `${truncated ? "<div class='preview-truncated'>Preview limited to the first 256 KB.</div>" : ""}<pre></pre>`;
        $("preview-content").querySelector("pre").textContent = text;
      } catch (error) {
        if (state.previewPath === path) previewUnavailable(error.message);
      }
    } else {
      previewUnavailable("This file type has no inline preview. Its size, location, and checksum are shown above.");
    }
  }

  function closeModal(name) {
    $(`${name}-modal`).hidden = true;
    if (name === "preview") {
      state.previewPath = null;
      $("preview-content").innerHTML = "";
    }
    if (name === "cleanup" && !state.deleting) state.cleanupPlans = [];
    if ($("preview-modal").hidden && $("cleanup-modal").hidden) document.body.style.overflow = "";
  }

  function openCleanup(groupIds) {
    const plans = groupIds.map((groupId) => {
      const group = findGroup(groupId);
      if (!group) return null;
      const keep = state.keep.get(groupId) || group.files[0].path;
      return { group, keep, targets: group.files.filter((file) => file.path !== keep) };
    }).filter(Boolean);
    const fileCount = plans.reduce((total, plan) => total + plan.targets.length, 0);
    if (!plans.length || !fileCount) {
      showToast("Nothing to clean", "There are no redundant copies in this selection.", "error");
      return;
    }
    if (plans.length > MAX_REVIEW_GROUPS || fileCount > MAX_REVIEW_FILES) {
      showToast("Review a smaller selection", `Bulk review is limited to ${MAX_REVIEW_GROUPS} groups and ${formatNumber(MAX_REVIEW_FILES)} files. Use each group’s Review cleanup button.`, "error");
      return;
    }
    state.cleanupPlans = plans;
    const savings = plans.reduce((total, plan) => total + plan.targets.reduce((sum, file) => sum + file.size, 0), 0);
    $("cleanup-summary").innerHTML = `<div><strong>${formatNumber(plans.length)}</strong><span>Groups</span></div><div><strong>${formatNumber(fileCount)}</strong><span>Files to delete</span></div><div><strong>${escapeHtml(formatBytes(savings))}</strong><span>Space to reclaim</span></div>`;
    $("cleanup-list").innerHTML = plans.map((plan, index) => {
      const keepFile = plan.group.files.find((file) => file.path === plan.keep);
      const rows = [
        `<div class="cleanup-file keep">${icon("check")}<div><strong>${escapeHtml(keepFile.name)}</strong><span>${escapeHtml(keepFile.path)}</span></div><em>KEEP</em></div>`,
        ...plan.targets.map((file) => `<div class="cleanup-file remove">${icon("trash")}<div><strong>${escapeHtml(file.name)}</strong><span>${escapeHtml(file.path)}</span></div><em>DELETE</em></div>`),
      ].join("");
      return `<section class="cleanup-group"><header class="cleanup-group-header">Group ${index + 1} · ${escapeHtml(plan.group.files[0].name)} · ${plan.targets.length} to delete</header>${rows}</section>`;
    }).join("");
    $("cleanup-acknowledge").checked = false;
    $("confirm-delete-button").disabled = true;
    $("confirm-delete-button").querySelector("span").textContent = `Delete ${formatNumber(fileCount)} ${fileCount === 1 ? "file" : "files"}`;
    $("cleanup-modal").hidden = false;
    document.body.style.overflow = "hidden";
  }

  async function confirmDelete() {
    if (state.deleting || !$("cleanup-acknowledge").checked || !state.cleanupPlans.length) return;
    const decisions = state.cleanupPlans.map((plan) => ({ groupId: plan.group.id, keep: plan.keep }));
    state.deleting = true;
    const button = $("confirm-delete-button");
    button.disabled = true;
    button.querySelector("span").textContent = "Verifying & deleting…";
    try {
      const response = await api("/api/delete", { method: "POST", body: JSON.stringify({ decisions }) });
      state.result = response.result;
      initializeKeepSelections();
      state.page = 1;
      renderAll();
      closeModal("cleanup");
      state.cleanupPlans = [];
      showToast("Cleanup complete", `Deleted ${formatNumber(response.deleted.length)} files and reclaimed ${formatBytes(response.freedBytes)}.`);
      if (response.errors.length) {
        showToast("Some files were not deleted", response.errors.map((item) => `${item.path}: ${item.error}`).join("; "), "error");
      }
    } catch (error) {
      showToast("Cleanup was not completed", error.message, "error");
    } finally {
      state.deleting = false;
      button.disabled = !$("cleanup-acknowledge").checked;
      const remaining = state.cleanupPlans.reduce((total, plan) => total + plan.targets.length, 0);
      button.querySelector("span").textContent = `Delete ${formatNumber(remaining)} files`;
    }
  }

  async function startScan() {
    if (!state.scanPaths.length) return;
    showSetupError();
    const button = $("start-scan-button");
    button.disabled = true;
    button.textContent = "Starting secure scan…";
    try {
      const appState = await api("/api/scan", {
        method: "POST",
        body: JSON.stringify({ roots: state.scanPaths, includeHidden: $("include-hidden").checked }),
      });
      state.result = null;
      state.keep.clear();
      handleAppState(appState);
    } catch (error) {
      showSetupError(error.message);
    } finally {
      button.innerHTML = `${icon("search")}Start smart scan${icon("arrow", "end-icon")}`;
      renderPathChips();
    }
  }

  function bindEvents() {
    $("add-path-button").addEventListener("click", () => addPath($("path-input").value));
    $("path-input").addEventListener("keydown", (event) => {
      if (event.key === "Enter") { event.preventDefault(); addPath(event.target.value); }
    });
    $("path-chips").addEventListener("click", (event) => {
      const button = event.target.closest("[data-remove-path]");
      if (!button) return;
      state.scanPaths.splice(Number(button.dataset.removePath), 1);
      renderPathChips();
    });
    $("suggestion-list").addEventListener("click", (event) => {
      const button = event.target.closest("[data-suggestion]");
      if (button) addPath(button.dataset.suggestion);
    });
    $("start-scan-button").addEventListener("click", startScan);
    $("cancel-scan-button").addEventListener("click", async () => {
      $("cancel-scan-button").disabled = true;
      try { await api("/api/scan/cancel", { method: "POST", body: "{}" }); }
      catch (error) { showToast("Could not cancel", error.message, "error"); }
      finally { $("cancel-scan-button").disabled = false; }
    });
    $("new-scan-button").addEventListener("click", () => {
      if (state.currentView === "setup" && state.result) {
        showView(state.returnView);
      } else {
        state.returnView = ["overview", "duplicates", "locations"].includes(state.currentView) ? state.currentView : "overview";
        if (state.result) state.scanPaths = [...state.result.roots];
        showSetupError();
        renderPathChips();
        showView("setup");
      }
    });
    document.querySelectorAll("[data-view]").forEach((button) => {
      button.addEventListener("click", () => showView(button.dataset.view));
    });
    $("group-search").addEventListener("input", (event) => { state.search = event.target.value; state.page = 1; renderGroups(); });
    $("category-filter").addEventListener("change", (event) => { state.category = event.target.value; state.page = 1; renderGroups(); });
    $("group-sort").addEventListener("change", (event) => { state.sort = event.target.value; state.page = 1; renderGroups(); });
    $("previous-page").addEventListener("click", () => { state.page -= 1; renderGroups(); });
    $("next-page").addEventListener("click", () => { state.page += 1; renderGroups(); });
    $("clear-filters-button").addEventListener("click", () => {
      state.search = ""; state.category = "all"; state.page = 1;
      $("group-search").value = ""; $("category-filter").value = "all"; renderGroups();
    });
    $("groups-list").addEventListener("change", (event) => {
      const radio = event.target.closest("input[data-keep-group]");
      if (!radio) return;
      state.keep.set(radio.dataset.keepGroup, radio.value);
      renderGroups();
      renderLocationPreview();
      renderLocations();
    });
    $("groups-list").addEventListener("click", (event) => {
      const preview = event.target.closest("[data-preview-path]");
      if (preview) { openPreview(preview.dataset.previewPath); return; }
      const clean = event.target.closest("[data-clean-group]");
      if (clean) openCleanup([clean.dataset.cleanGroup]);
    });
    $("top-groups").addEventListener("click", (event) => {
      const button = event.target.closest("[data-open-group]");
      if (button) openGroup(button.dataset.openGroup);
    });
    $("review-all-button").addEventListener("click", () => openCleanup(filteredGroups().map((group) => group.id)));
    document.addEventListener("click", (event) => {
      const close = event.target.closest("[data-close]");
      if (!close) return;
      if (close.dataset.close === "cleanup" && state.deleting) return;
      closeModal(close.dataset.close);
    });
    document.addEventListener("keydown", (event) => {
      if (event.key !== "Escape") return;
      if (!$("cleanup-modal").hidden && !state.deleting) closeModal("cleanup");
      else if (!$("preview-modal").hidden) closeModal("preview");
    });
    $("cleanup-acknowledge").addEventListener("change", (event) => {
      $("confirm-delete-button").disabled = !event.target.checked || state.deleting;
    });
    $("confirm-delete-button").addEventListener("click", confirmDelete);
  }

  async function init() {
    bindEvents();
    renderPathChips();
    try {
      state.config = await api("/api/config");
      renderSuggestions();
      renderPathChips();
    } catch (error) {
      showSetupError(`Cannot connect to the local scanner: ${error.message}`);
    }
    try {
      handleAppState(await api("/api/state"));
    } catch (error) {
      showSetupError(`Cannot read scanner status: ${error.message}`);
    }
  }

  init();
})();
