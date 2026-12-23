// End-to-end: the real app, driven through WebDriver, working on a real NTFS
// volume in a disk image. What it writes is checked with ntfs-3g's own tools.
//
//   npx tauri build --debug --no-bundle && npm run e2e
//
// Linux only: Apple offers no WebDriver for WKWebView. The parts that differ
// on macOS and Windows are covered by the engine workflow on real devices.
import { test, after, before } from "node:test";
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { gunzipSync } from "node:zlib";
import { remote } from "webdriverio";

const root = resolve(import.meta.dirname, "..");
const app = join(root, "target/debug/ntfs-bridge");
const shots = process.env.E2E_SCREENSHOTS;
const work = mkdtempSync(join(tmpdir(), "ntfs-bridge-e2e-"));
const image = join(work, "drive.img");
const out = join(work, "saida");
const film = Buffer.alloc(9_000_000, (_, i) => i);
for (let i = 0; i < film.length; i++) film[i] = (i * 31 + (i >> 8)) & 255;

let driver, browser;

const byText = (tag, text) => browser.$(`//${tag}[normalize-space(.)="${text}"]`);
const button = (text) => byText("button", text);
const labelled = (label) => browser.$(`[aria-label="${label}"]`);
const row = (name) => browser.$(`//*[@role="option"][.//span[normalize-space(.)="${name}"]]`);
const rows = () => browser.execute(() => [...document.querySelectorAll('[role="option"] .col-name')].map((e) => e.title));
const waitText = (text) =>
  browser.waitUntil(async () => (await browser.$("body").getText()).includes(text), {
    timeout: 15_000,
    timeoutMsg: `“${text}” did not appear`,
  });
const shot = async (name) => {
  if (!shots) return;
  mkdirSync(shots, { recursive: true });
  await browser.pause(700);
  await browser.saveScreenshot(join(shots, `${name}.png`));
};

before(async () => {
  writeFileSync(image, gunzipSync(readFileSync(join(root, "crates/ntfs-core/tests/fixtures/ntfs-64m.img.gz"))));
  mkdirSync(join(work, "Viagem a Lisboa/fotos"), { recursive: true });
  mkdirSync(out);
  writeFileSync(join(work, "Viagem a Lisboa/fotos/praia.jpg"), "uma foto");
  writeFileSync(join(work, "Relatório final.txt"), "versão 1");
  writeFileSync(join(work, "filme.mp4"), film);
  driver = spawn("tauri-driver", [], {
    stdio: "inherit",
    env: {
      ...process.env,
      NTFS_BRIDGE_IMAGES: image,
      NTFS_BRIDGE_PICK_SOURCES: ["Viagem a Lisboa", "Relatório final.txt", "filme.mp4"]
        .map((n) => join(work, n))
        .join(":"),
      NTFS_BRIDGE_PICK_DESTINATION: out,
    },
  });
  for (let i = 0; ; i++) {
    try {
      browser = await remote({
        hostname: "127.0.0.1",
        port: 4444,
        logLevel: "error",
        connectionRetryCount: 0,
        capabilities: { "tauri:options": { application: app }, "wdio:enforceWebDriverClassic": true },
      });
      break;
    } catch (e) {
      if (i > 20) throw e;
      await new Promise((r) => setTimeout(r, 300));
    }
  }
});

after(async () => {
  await browser?.deleteSession().catch(() => {});
  driver?.kill();
});

const step = (name, fn) =>
  test(name, async () => {
    try {
      await fn();
    } catch (e) {
      await shot(`falha-${name.replace(/\W+/g, "-")}`);
      throw e;
    }
  });

step("finds the drive and opens it", async () => {
  await waitText("Seu drive está pronto");
  await shot("1-inicio");
  await button("Abrir Viagem").click();
  await waitText("O drive está vazio");
  await shot("2-vazio");
});

step("copies files and folders to the drive", async () => {
  await button("Copiar arquivos para o drive").click();
  await waitText("3 itens copiados para o drive");
  assert.deepEqual(await rows(), ["Viagem a Lisboa", "filme.mp4", "Relatório final.txt"]);
  await shot("3-copiado");
});

const clearSelection = async () => {
  await browser.execute(() => document.querySelector('[role="listbox"]').focus());
  await browser.keys("Escape");
};

step("asks before replacing, and can keep both", async () => {
  await clearSelection();
  await button("Copiar arquivos para o drive").click();
  await waitText("3 itens já existem no destino");
  await shot("4-conflito");
  await button("Manter os dois").click();
  await row("filme (2).mp4").waitForExist({ timeout: 15_000 });
  assert.equal((await rows()).length, 6);
});

step("creates a folder and refuses names Windows cannot use", async () => {
  await clearSelection();
  await button("Nova pasta").click();
  await labelled("Nome").setValue("notas: 2026");
  await waitText("O Windows não aceita");
  await shot("5-nome-invalido");
  await labelled("Nome").setValue("Projetos");
  await button("Criar pasta").click();
  await row("Projetos").waitForExist();
});

step("renames and deletes", async () => {
  await row("filme (2).mp4").click();
  await button("Renomear").click();
  await labelled("Nome").setValue("Filme antigo.mp4");
  await browser.$('dialog button[type="submit"]').click();
  await row("Filme antigo.mp4").waitForExist();
  await browser.$("dialog").waitForExist({ reverse: true });
  await row("Filme antigo.mp4").click();
  await button("Excluir").click();
  await waitText("A exclusão é definitiva");
  await shot("6-excluir");
  await browser.$("dialog .danger").click();
  await row("Filme antigo.mp4").waitForExist({ reverse: true, timeout: 10_000 });
});

step("opens folders and goes back", async () => {
  await row("Viagem a Lisboa").doubleClick();
  await row("fotos").waitForExist();
  await row("fotos").doubleClick();
  await row("praia.jpg").waitForExist();
  await shot("7-pasta");
  await labelled("Pasta acima").click();
  await row("fotos").waitForExist();
  await labelled("Pasta acima").click();
  await row("Projetos").waitForExist();
});

step("filters without caring about accents", async () => {
  await browser.$('input[type="search"]').setValue("relatorio");
  await browser.waitUntil(async () => (await rows()).length === 2);
  // clearValue() does not reach React, and keys() presses a list as one chord.
  for (let i = 0; i < 9; i++) await browser.keys("Backspace");
  await browser.waitUntil(async () => (await rows()).length > 2);
});

step("copies back to the computer, byte for byte", async () => {
  await row("filme.mp4").click();
  await shot("8-selecao");
  await button("Copiar para o computador").click();
  await waitText("1 item copiado para o computador");
  assert.ok(readFileSync(join(out, "filme.mp4")).equals(film));
});

step("ejects, leaving a healthy volume other tools can read", async () => {
  await labelled("Ejetar Viagem").click();
  await waitText("Já pode desconectar o cabo");
  const cat = (path) =>
    execFileSync("ntfscat", [image, path], {
      maxBuffer: 1 << 26,
      env: { ...process.env, LC_ALL: "C.UTF-8" },
    });
  assert.ok(cat("/filme.mp4").equals(film));
  assert.equal(cat("/Relatório final.txt").toString(), "versão 1");
  assert.equal(cat("/Viagem a Lisboa/fotos/praia.jpg").toString(), "uma foto");
  execFileSync("ntfsresize", ["--info", "--force", "--no-progress-bar", image]);
});
