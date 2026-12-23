// Agent-like browser sessions: one screenshot after every action (click, type, scroll, navigate).
// usage: node seq_web.js WORK OUTDIR
const { chromium } = require('playwright');
const fs = require('fs'), path = require('path');
(async () => {
  const [, , work, out] = process.argv;
  const H = f => 'file://' + path.resolve(work, 'html', f);
  const doc = 'file://' + path.resolve(work, 'repo/target/doc/log');
  const browser = await chromium.launch();

  async function session(name, w, h, steps) {
    const dir = path.join(out, name); fs.mkdirSync(dir, { recursive: true });
    const ctx = await browser.newContext({ viewport: { width: w, height: h } });
    const page = await ctx.newPage();
    let n = 0;
    const shot = async () => { await page.waitForTimeout(150);
      await page.screenshot({ path: path.join(dir, String(n++).padStart(3, '0') + '.png') }); };
    for (const s of steps) { try { await s(page); } catch (e) { console.log(name, 'step failed:', e.message.split('\n')[0]); } await shot(); }
    console.log(name, n, 'frames');
    await ctx.close();
  }
  const scroll = dy => p => p.mouse.wheel(0, dy);
  const go = u => p => p.goto(u);
  const click = sel => p => p.click(sel, { timeout: 2000 });
  const type = (sel, t) => async p => { await p.click(sel, { timeout: 2000 }); await p.keyboard.type(t, { delay: 0 }); };
  const key = k => p => p.keyboard.press(k);

  // 1. "agent" browsing docs, a form, mail and chat at 1280x800 (a common agent screen size)
  const a = [go(doc + '/index.html'), scroll(300), scroll(300), click('a[href="macro.info.html"]'), scroll(400),
    go(doc + '/trait.Log.html'), scroll(500), scroll(500), key('s'), p => p.keyboard.type('record'), key('Enter'),
    go(doc + '/struct.Record.html'), scroll(600), scroll(600), scroll(-1200),
    go(H('settings_0.html')), click('input[type=checkbox]'), type('input:not([type])', ' hello agent'),
    scroll(300), click('button'), scroll(300), scroll(300),
    go(H('mail.html'))];
  for (let i = 1; i <= 8; i++) a.push(click(`tr:nth-child(${i}) input`));
  a.push(scroll(400), scroll(400), go(H('chat_0.html')), scroll(500), scroll(500), scroll(500),
    go(H('kanban.html')), p => p.mouse.move(400, 300), p => p.mouse.move(700, 320), scroll(200),
    go(H('readme_0.html')), scroll(500), scroll(500), scroll(500), scroll(500));
  await session('web_agent', 1280, 800, a);

  // 2. reading: scroll a long README at 1920x1080
  const b = [go(H('readme_9.html'))];
  for (let i = 0; i < 40; i++) b.push(scroll(i % 9 == 8 ? -300 : 240));
  await session('web_scroll', 1920, 1080, b);

  // 3. dark-mode chat with typing into a composer that grows
  const c = [go(H('chat_1.html')), p => p.evaluate(() => {
    const t = document.createElement('textarea'); t.id = 'cmp';
    t.style = 'position:fixed;bottom:12px;left:276px;right:16px;height:70px;background:#222529;color:#ddd;border:1px solid #555;border-radius:8px;font:14px Inter';
    document.body.appendChild(t); })];
  const msg = 'Ran the screenshot benchmark again; SCX6 beats WebP on terminals by 13 percent now. ';
  for (let i = 0; i < 30; i++) c.push(async p => { await p.focus('#cmp'); await p.keyboard.type(msg.slice(i * 3, i * 3 + 3), { delay: 0 }); });
  await session('web_chat_typing', 1920, 1080, c);
  await browser.close();
})();
