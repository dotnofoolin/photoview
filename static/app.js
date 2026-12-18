// photoview — small progressive enhancements on top of htmx.
(() => {
  "use strict";
  const $ = (s) => document.querySelector(s);
  const preloaded = [];

  // Runs on first load and after every htmx swap.
  function init() {
    // Grid thumbnail size slider.
    const zoom = $("#zoom");
    if (zoom && !zoom.dataset.ready) {
      zoom.dataset.ready = "1";
      const saved = localStorage.getItem("pv-tile");
      if (saved) zoom.value = saved;
      zoom.addEventListener("input", () => {
        document.documentElement.style.setProperty("--tile", zoom.value + "px");
        localStorage.setItem("pv-tile", zoom.value);
      });
    }
    // Viewer: warm the browser cache with neighbouring photos.
    const viewer = $("#viewer");
    if (viewer) {
      preloaded.length = 0;
      for (const src of (viewer.dataset.preload || "").split(" ").filter(Boolean)) {
        const img = new Image();
        img.decoding = "async";
        img.src = src;
        preloaded.push(img);
      }
    }
  }
  document.addEventListener("DOMContentLoaded", init);
  document.addEventListener("htmx:load", init);

  // Remember which folder page opened the viewer, so closing it can go
  // "back" (restoring scroll position) instead of reloading the folder.
  document.addEventListener("click", (e) => {
    const base = document.body.dataset.base || "";
    const a = e.target.closest && e.target.closest(`a[href^='${base}/view/']`);
    if (a && document.querySelector(".page.browse")) {
      sessionStorage.setItem("pv-from", location.pathname);
    }
  }, true);

  function closeViewer(e) {
    const viewer = $("#viewer");
    if (!viewer) return false;
    if (sessionStorage.getItem("pv-from") === viewer.dataset.folder && history.length > 1) {
      if (e) { e.preventDefault(); e.stopPropagation(); }
      sessionStorage.removeItem("pv-from");
      history.back();
      return true;
    }
    return false;
  }

  document.addEventListener("click", (e) => {
    const up = e.target.closest && e.target.closest("[data-nav='up']");
    if (up) closeViewer(e);
  }, true);

  function go(which) {
    const link = document.querySelector(`[data-nav='${which}']`);
    if (link) link.click();
  }

  document.addEventListener("keydown", (e) => {
    if (!$("#viewer") || e.metaKey || e.ctrlKey || e.altKey) return;
    switch (e.key) {
      case "ArrowLeft": go("prev"); break;
      case "ArrowRight": case " ": go("next"); break;
      case "Escape": if (!closeViewer()) go("up"); break;
      case "d": { const d = document.querySelector("a[download]"); if (d) d.click(); break; }
      default: return;
    }
    e.preventDefault();
  });

  // Swipe left/right between photos on touch screens.
  let touch = null;
  document.addEventListener("touchstart", (e) => {
    if ($("#viewer") && e.touches.length === 1) touch = { x: e.touches[0].clientX, y: e.touches[0].clientY };
  }, { passive: true });
  document.addEventListener("touchend", (e) => {
    if (!touch || e.changedTouches.length !== 1) return;
    const dx = e.changedTouches[0].clientX - touch.x;
    const dy = e.changedTouches[0].clientY - touch.y;
    touch = null;
    if (Math.abs(dx) > 50 && Math.abs(dx) > Math.abs(dy) * 1.5) go(dx < 0 ? "next" : "prev");
  }, { passive: true });
})();
