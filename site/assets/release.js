// The release's version, download links, sizes and hashes come from
// /releases/latest.json only: the installer script writes it, and the app's
// update check reads the same file. Without it the page keeps its fallbacks:
// links to the latest GitHub release, no version text.
//   data-version="v{v}"           text = the template with {v} = the version
//   data-release                  href = that version's release page
//   data-file="x64-setup.exe"     href = that file; inside .file blocks also
//                                 fills .name (with the size) and the .hash <code>
(async () => {
  let m;
  try {
    m = await (await fetch("/releases/latest.json", { cache: "no-cache" })).json();
  } catch {
    return;
  }
  const v = m.version;
  if (!v) return;
  const base = "https://github.com/ismailian/SplitView/releases";
  document.querySelectorAll("[data-version]").forEach((el) => {
    el.textContent = el.dataset.version.replaceAll("{v}", v);
  });
  document.querySelectorAll("[data-release]").forEach((a) => {
    a.href = `${base}/tag/v${v}`;
  });
  const files = m.files || [];
  document.querySelectorAll("[data-file]").forEach((el) => {
    const name = `SplitView_${v}_${el.dataset.file}`;
    if (el.tagName === "A") {
      el.href = `${base}/download/v${v}/${name}`;
      return;
    }
    const f = files.find((x) => x.name === name);
    const mb = f ? ` · ${(f.size / 1048576).toFixed(1)} MB` : "";
    el.querySelector(".name").textContent = name + mb;
    const hash = el.querySelector(".hash");
    if (f && f.sha256 && hash) {
      hash.querySelector("code").textContent = f.sha256;
      hash.hidden = false;
    }
  });
})();
