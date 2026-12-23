// The refund buttons in the widget: pick a payment, confirm, and the choice stays locked after a reload.
// Run by tools/captain-stripe-test.py when PLAYWRIGHT=1; needs its mock servers.
const { chromium } = require('playwright');
const { BASE, WEBSITE_TOKEN: WT, AUTH_TOKEN, SCREENSHOT } = process.env;
(async () => {
  const b = await chromium.launch();
  const p = await b.newPage({ viewport: { width: 400, height: 720 } });
  const errors = [];
  p.on('pageerror', (e) => errors.push(e.message));
  await p.addInitScript(([k, v]) => localStorage.setItem(k, v), [`pulsar.widget.${WT}`, AUTH_TOKEN]);
  await p.goto(`${BASE}/app/widget?website_token=${WT}`);
  await p.getByRole('button', { name: /15\.00 USD/ }).last().click();
  const yes = p.getByRole('button', { name: 'Yes, refund 15.00 USD' }).last();
  await yes.click({ timeout: 8000 });
  await p.getByText('Your refund of 15.00 USD is on its way').waitFor({ timeout: 8000 });
  if (SCREENSHOT) await p.screenshot({ path: SCREENSHOT });
  await p.reload();
  await yes.waitFor({ timeout: 8000 });
  const locked = (await yes.isDisabled()) && (await yes.getAttribute('aria-pressed')) === 'true';
  await b.close();
  console.log(JSON.stringify({ locked, errors }));
  process.exit(locked && !errors.length ? 0 : 1);
})();
