// Screenshot pages listed in web.json (from web_prep.py).
// usage: node web.js WORK/web.json OUTDIR
const { chromium } = require('playwright');
const fs = require('fs'), path = require('path');
(async () => {
  const [, , list, outDir] = process.argv;
  fs.mkdirSync(outDir, { recursive: true });
  const shots = JSON.parse(fs.readFileSync(list));
  const browser = await chromium.launch({ args: ['--allow-file-access-from-files'] });
  for (const s of shots) {
    const ctx = await browser.newContext({
      viewport: { width: s.w, height: s.h }, deviceScaleFactor: s.dpr,
      colorScheme: s.dark ? 'dark' : 'light', isMobile: s.w < 500, hasTouch: s.w < 500,
    });
    if (s.theme) await ctx.addInitScript(t => {
      localStorage.setItem('rustdoc-theme', t); localStorage.setItem('rustdoc-use-system-theme', 'false');
    }, s.theme);
    const page = await ctx.newPage();
    await page.goto(s.url, { waitUntil: 'load' });
    await page.waitForTimeout(300);
    const opt = { path: path.join(outDir, s.name + '.png') };
    if (s.full) {
      const h = await page.evaluate(() => document.documentElement.scrollHeight);
      opt.clip = { x: 0, y: 0, width: s.w, height: Math.min(h, s.maxh || h) };
      opt.fullPage = true;
    }
    await page.screenshot(opt);
    console.log('shot', s.name);
    await ctx.close();
  }
  await browser.close();
})();
