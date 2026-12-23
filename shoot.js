// Screenshot each generated page to PNG (viewport-sized, not full page).
const { chromium } = require('playwright');
const fs = require('fs'), path = require('path');
(async () => {
  const [, , pagesDir, outDir] = process.argv;
  fs.mkdirSync(outDir, { recursive: true });
  const pages = JSON.parse(fs.readFileSync(path.join(pagesDir, 'pages.json')));
  const browser = await chromium.launch();
  for (const [name, p, w, h, dpr] of pages) {
    const ctx = await browser.newContext({ viewport: { width: w, height: h }, deviceScaleFactor: dpr });
    const page = await ctx.newPage();
    await page.goto('file://' + path.resolve(p));
    await page.screenshot({ path: path.join(outDir, name + '.png') });
    await ctx.close();
  }
  await browser.close();
})();
