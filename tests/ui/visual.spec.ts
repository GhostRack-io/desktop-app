import { test, expect } from '@playwright/test';
import { address, fixture, openDesktop } from './fixtures';
import { mkdir } from 'node:fs/promises';
const shots='artifacts/visual-review';

for (const theme of ['light', 'dark']) test(`receiving address picker fits beside Copy address in ${theme} mode`, async ({ page }) => {
  const state = structuredClone(fixture);
  state.settings.theme = theme;
  const addresses = Array.from({ length: 10 }, (_, index) => address.slice(0, -1) + index);
  state.wallet.addresses.data = { addresses };
  await openDesktop(page, state);
  await page.getByRole('link', { name: 'Wallet', exact: true }).click();
  await page.getByRole('tab', { name: 'Receive' }).click();
  const picker = page.getByRole('combobox', { name: 'Receiving address' });
  const copy = page.getByRole('button', { name: 'Copy address', exact: true });
  const qr = page.locator('#receive-qr');
  await expect(qr).toHaveAttribute('width', '200');
  const firstQr = await qr.evaluate(canvas => (canvas as HTMLCanvasElement).toDataURL());
  await picker.selectOption({ label: 'Address 10' });
  await expect(page.locator('#receive-address')).toHaveText(addresses[9]);
  await expect.poll(() => qr.evaluate(canvas => (canvas as HTMLCanvasElement).toDataURL())).not.toBe(firstQr);

  await mkdir(shots, { recursive: true });
  for (const width of [390, 1440]) {
    await page.setViewportSize({ width, height: 900 });
    const pickerBox = (await picker.boundingBox())!;
    const copyBox = (await copy.boundingBox())!;
    expect(pickerBox.x + pickerBox.width).toBeLessThan(copyBox.x);
    expect(Math.abs(pickerBox.y - copyBox.y)).toBeLessThan(1);
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(width);
    await page.locator('.address-box').screenshot({ path: `${shots}/receive-picker-${theme}-${width}.png` });
  }
});

for (const theme of ['light', 'dark']) test(`Discovered wallets spans the form and Theme stays compact in ${theme} mode`, async ({ page }) => {
  const state = structuredClone(fixture);
  state.settings.theme = theme;
  const walletPath = '/home/operator/wallets/discovered-wallet.dat';
  state.wallets.data = { wallets: [
    { wallet_file: walletPath, fingerprint: '4294967295', address },
    { wallet_file: '/home/operator/wallets/locked.dat', fingerprint: '1234567890' },
  ] };
  await openDesktop(page, state);
  await page.getByRole('link', { name: 'Settings', exact: true }).click();
  const wallets = page.getByRole('combobox', { name: 'Discovered wallets' });
  const themes = page.getByRole('combobox', { name: 'Theme', exact: true });
  await wallets.selectOption(walletPath);
  await expect(page.getByLabel('MMX wallet file', { exact: true })).toHaveValue(walletPath);
  await themes.selectOption('system');

  await mkdir(shots, { recursive: true });
  for (const width of [390, 1440]) {
    await page.setViewportSize({ width, height: 900 });
    for (const picker of [wallets, themes]) {
      const { fieldWidth, availableWidth, appearance } = await picker.evaluate(select => {
        const section = select.closest('section')!;
        const style = getComputedStyle(section);
        return {
          fieldWidth: select.getBoundingClientRect().width,
          availableWidth: section.clientWidth - parseFloat(style.paddingLeft) - parseFloat(style.paddingRight),
          appearance: getComputedStyle(select).appearance,
        };
      });
      expect(appearance).toBe('none');
      if (picker === wallets) expect(fieldWidth).toBeCloseTo(availableWidth, 0);
      else expect(fieldWidth).toBeLessThan(availableWidth);
    }
    await page.locator('#settings-form').screenshot({ path: `${shots}/settings-pickers-${theme}-${width}.png` });
  }
  await page.getByRole('button', { name: 'Save settings' }).click();
  await expect(page.getByRole('status')).toContainText('Settings saved');
  await expect(themes).toHaveValue('system');
});

for (const theme of ['light', 'dark']) test(`payment, deposit and payout rows fit compact columns in ${theme} mode`, async ({ page }) => {
  const state = structuredClone(fixture);
  state.settings.theme = theme;
  const transactionId = 'ba'.repeat(32);
  const timestamp = '2026-12-15T21:56:12Z';
  (state.operations as unknown[]).push(
    { id: 'confirmed', kind: 'top_up', state: 'included', transaction_id: transactionId, created_at: Date.parse(timestamp) / 1000, review: { amount: '500' }, confirmations: 10 },
    { id: 'pending', kind: 'send', state: 'pending', transaction_id: 'cd'.repeat(32), created_at: Date.parse(timestamp) / 1000, review: { amount: '0.000001' }, confirmations: 2 },
  );
  state.deposits.data = { items: [
    { transaction_id: transactionId, observed_at: timestamp, amount_mmx_atomic: '10000000000', amount_microusd: '500000000', state: 'credited' },
  ] };
  state.provider_balance.data = { pending_payout_microusd: '0', on_the_way_mmx_atomic: '0', available_payout_mmx_atomic: '0', payout_address: address };
  state.payouts.data = [
    { payout_id: 'confirmed', requested_at: timestamp, destination_address: address, amount_mmx_atomic: '1356412160', state: 'confirmed', chain_transaction_id: transactionId },
  ];
  await openDesktop(page, state);
  await mkdir(shots, { recursive: true });
  for (const [view, title] of [['Overview', 'Recent activity'], ['Wallet', 'Saved payments'], ['Account', 'GhostRack deposits'], ['Payouts', 'Payout history']]) {
    await page.getByRole('link', { name: view, exact: true }).click();
    const panel = page.locator('section').filter({ has: page.getByRole('heading', { name: title, exact: true }) });
    const row = panel.locator('.operation, tbody tr').last();
    await expect(row).toBeVisible();
    for (const width of [1440, 390]) {
      await page.setViewportSize({ width, height: 900 });
      if (width === 1440) await expect.poll(async () => (await row.boundingBox())?.height ?? Infinity).toBeLessThan(60);
      if (width === 390 && (view === 'Overview' || view === 'Wallet')) {
        const pending = panel.locator('.operation').first();
        await expect.poll(async () => (await pending.locator('h3').boundingBox())?.height ?? Infinity).toBeLessThan(48);
      }
      expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(width);
      await panel.screenshot({ path: `${shots}/compact-${view.toLowerCase()}-${theme}-${width}.png` });
    }
  }
  const checkStatus = page.getByRole('region', { name: 'Payout history' }).getByRole('button', { name: 'Check status' });
  await checkStatus.click();
  await expect(checkStatus).toBeFocused();
});

test('review desktop pages and long paths at common window sizes',async({page})=>{
  await mkdir(shots,{recursive:true});
  const state=structuredClone(fixture);
  state.settings.wallet_file='/home/new-user/private key backups/'+ 'long folder name/'.repeat(7) + 'mmxwallet.dat';
  state.ghost_seed_file=state.settings.ghost_seed_file='/home/new-user/private key backups/'+ 'long folder name/'.repeat(7) + 'account.seed';
  await openDesktop(page,state);
  for(const width of [760,800,1024,1180,1600]) {
    await page.setViewportSize({width,height:width<1000 ? 600 : 820});
    for(const hash of ['home','wallet','account','settings']) {
      await page.goto('/#'+hash);
      await expect(page.locator('#main h1')).toBeVisible();
      if(hash==='wallet') await page.getByRole('tab',{name:'Receive'}).click();
      await page.screenshot({animations:'disabled',path:`${shots}/${hash}-${width}.png`,fullPage:true});
      const overflow=await page.evaluate(()=>({width:innerWidth,scroll:document.documentElement.scrollWidth,main:document.querySelector('#main')!.getBoundingClientRect().toJSON()}));
      expect(overflow.scroll,`${hash} at ${width}px`).toBeLessThanOrEqual(width);
      if(hash==='home') {
        const cards=await page.locator('.balance-block').evaluateAll(nodes=>nodes.map(n=>n.getBoundingClientRect().width));
        expect(Math.abs(cards[0]-cards[1])).toBeLessThan(1);
      }
    }
  }
});
test('review small-window payment and restore dialogs',async({page})=>{
  await mkdir(shots,{recursive:true});
  await page.setViewportSize({width:800,height:600});
  await openDesktop(page);
  await page.getByRole('button',{name:'Send MMX'}).click();
  await page.getByLabel('Recipient address').fill(address);
  await page.getByLabel('Amount in MMX').fill('0.000001');
  await page.getByLabel('Memo (optional)').fill('long memo with punctuation and 世界');
  await page.getByRole('button',{name:'Review payment'}).click();
  await page.screenshot({animations:'disabled',path:`${shots}/payment-800.png`});
  await page.getByRole('button',{name:'Confirm and send'}).scrollIntoViewIfNeeded();
  await expect(page.getByRole('button',{name:'Confirm and send'})).toBeInViewport();
  await page.screenshot({animations:'disabled',path:`${shots}/payment-800-scrolled.png`});
  await page.getByRole('button',{name:'Close dialog'}).click();
  await page.getByRole('link',{name:'Account'}).click();
  await page.getByLabel('Approval link or request ID').fill('d991d038-bbfc-4a9b-82dd-0d1cf33281b7');
  await page.getByRole('button',{name:'Review request'}).click();
  await page.getByRole('button',{name:'Authorize restore',exact:true}).scrollIntoViewIfNeeded();
  await expect(page.getByLabel('I reviewed the destination and charge, and authorize this restore.')).toBeInViewport();
  await expect(page.getByRole('button',{name:'Authorize restore',exact:true})).toBeInViewport();
  await page.screenshot({animations:'disabled',path:`${shots}/restore-800.png`});
});

test('review the instance action dialog at small and wide windows in both themes',async({page})=>{
  await mkdir(shots,{recursive:true});
  // The lines the instance name in the dialog title is drawn on.
  const nameLines=()=>page.evaluate(()=>{
    const name=document.querySelector('#dialog-title .title-name')!, range=document.createRange();
    range.selectNodeContents(name);
    return new Set([...range.getClientRects()].map(rect=>Math.round(rect.top))).size;
  });
  for (const theme of ['light','dark']) {
    const state=structuredClone(fixture); state.settings.theme=theme;
    await openDesktop(page,state);
    for (const width of [760,1180]) {
      await page.setViewportSize({width,height:width<1000 ? 600 : 820});
      await page.goto('/#account');
      for (const [reference,kind] of [['c0000000-0000-4000-8000-000000002962','rescue'],['c0000000-0000-4000-8000-000000002963','reset'],['c0000000-0000-4000-8000-000000002964','long'],['c0000000-0000-4000-8000-000000002961','reinstall']]) {
        await page.getByLabel('Approval link or request ID').fill(reference);
        await page.getByRole('button',{name:'Review request'}).click();
        await page.getByRole('button',{name:'Approve',exact:true}).scrollIntoViewIfNeeded();
        await expect(page.getByRole('button',{name:'Approve',exact:true})).toBeInViewport();
        const sizes=await page.evaluate(()=>({scroll:document.documentElement.scrollWidth,dialog:[...document.querySelectorAll('#dialog .fact dd, #dialog .modal-body, #dialog .modal-head h2')].every(node=>node.scrollWidth <= node.clientWidth)}));
        expect(sizes.scroll).toBeLessThanOrEqual(width);
        expect(sizes.dialog).toBe(true);
        // A name that fits the dialog is never broken, as at its hyphens; a longer one wraps inside it.
        if (kind === 'long') expect(await nameLines()).toBeGreaterThan(1);
        else expect(await nameLines()).toBe(1);
        const buttons=await page.locator('#dialog .modal-actions button').evaluateAll(nodes=>nodes.map(n=>n.getBoundingClientRect().top));
        expect(Math.abs(buttons[0]-buttons[1])).toBeLessThan(1);
        await page.screenshot({animations:'disabled',path:`${shots}/instance-action-${kind}-${theme}-${width}-end.png`});
        await page.locator('#dialog-title').scrollIntoViewIfNeeded();
        await page.screenshot({animations:'disabled',path:`${shots}/instance-action-${kind}-${theme}-${width}.png`});
        await page.getByRole('button',{name:'Cancel',exact:true}).click();
      }
    }
  }
});

test('app bar and page headings stay fixed when views change or scroll',async({page})=>{
  await page.setViewportSize({width:1600,height:1000});
  await openDesktop(page);
  const before=await page.locator('#main').boundingBox();
  await page.getByRole('link',{name:'Settings'}).click();
  const after=await page.locator('#main').boundingBox();
  expect(after!.y).toBe(before!.y);
  await page.getByRole('button',{name:'Save settings'}).scrollIntoViewIfNeeded();
  expect((await page.locator('.desktop-bar').boundingBox())!.y).toBe(0);
  await expect(page.getByRole('link',{name:'Overview'})).toBeInViewport();
  // Fixed, not sticky (WebKitGTK scrolls by copying past fixed boxes), the rail still spans the window.
  expect(await page.evaluate(()=>[getComputedStyle(document.querySelector('.desktop-bar')!).position,getComputedStyle(document.querySelector('.desktop-sidebar')!).position])).toEqual(['fixed','fixed']);
  const rail=(await page.locator('.desktop-sidebar').boundingBox())!;
  expect(rail.y+rail.height).toBe(1000);
});

test('the app bar wears the website theme: its opaque bar, an edge, the lockup at 32 px and the website fonts',async({page})=>{
  const fonts:string[]=[];
  page.on('response',response=>{if(response.url().endsWith('.woff2')) fonts.push(`${response.url().split('/').pop()} ${response.status()}`);});
  await openDesktop(page);
  const bar=await page.locator('.desktop-bar').evaluate(node=>({image:getComputedStyle(node).backgroundImage,border:getComputedStyle(node).borderBottomStyle,rail:getComputedStyle(document.querySelector('.desktop-sidebar')!).backgroundColor}));
  // Content scrolls under the bar, and text on a sticky layer needs an opaque one:
  // its bottom layer, under the website's see-through art.
  expect(bar.image).toContain('linear-gradient');
  expect(bar.image.slice(bar.image.lastIndexOf('linear-gradient'))).not.toContain('rgba');
  expect(bar.rail).toMatch(/^rgb\(/);
  expect(bar.border).toBe('solid');
  const lockup=(await page.locator('.desktop-brand svg').boundingBox())!;
  expect(lockup.height).toBe(32);
  expect(Math.round(lockup.width)).toBe(138);
  const loaded=await page.evaluate(()=>Promise.all(['16px "Instrument Sans"','16px "Geist Mono"'].map(font=>document.fonts.load(font).then(faces=>faces.length,()=>0))));
  expect(loaded).toEqual([1,1]);
  expect([...new Set(fonts)].sort()).toEqual(['geist-mono.woff2 200','instrument-sans.woff2 200']);
});

test('the backdrop is drawn once as a bitmap that scrolls with the page',async({page})=>{
  await page.setViewportSize({width:1180,height:600});
  await openDesktop(page);
  await page.getByRole('link',{name:'Settings'}).click();
  await expect(page.locator('html')).toHaveAttribute('data-backdrop','');
  const backdrop=()=>page.evaluate(()=>({image:getComputedStyle(document.body).backgroundImage,attachment:getComputedStyle(document.body).backgroundAttachment,glows:getComputedStyle(document.body,'::before').display,art:getComputedStyle(document.body,'::after').display}));
  const first=await backdrop();
  expect(first).toEqual({image:expect.stringContaining('blob:'),attachment:'scroll',glows:'none',art:'none'});
  // A snapshot writes the same theme again; that alone draws nothing new.
  await page.evaluate(()=>{ document.documentElement.dataset.theme=document.documentElement.dataset.theme ?? ''; });
  await page.waitForTimeout(400);
  expect((await backdrop()).image).toBe(first.image);
});

test('skip to content preserves the current view',async({page})=>{
  await openDesktop(page);
  await page.getByRole('link',{name:'Wallet',exact:true}).click();
  await page.locator('.skip-link').focus();
  await page.keyboard.press('Enter');
  await expect(page.getByRole('heading',{name:'Your MMX wallet.'})).toBeVisible();
  await expect(page.locator('#main')).toBeFocused();
});

test('settings inputs and the restore review button align with adjacent controls',async({page})=>{
  await openDesktop(page);
  for(const width of [800,1180]) {
    await page.setViewportSize({width,height:820});
    await page.getByRole('link',{name:'Settings',exact:true}).click();
    const account=await page.getByLabel('MMX derivation account',{exact:true}).boundingBox();
    const addresses=await page.getByLabel('Addresses to scan',{exact:true}).boundingBox();
    expect(Math.abs(account!.y-addresses!.y)).toBeLessThan(1);
    expect(Math.abs(account!.height-addresses!.height)).toBeLessThan(1);
    await page.getByRole('link',{name:'Account',exact:true}).click();
    const reference=await page.getByLabel('Approval link or request ID').boundingBox();
    const button=await page.getByRole('button',{name:'Review request',exact:true}).boundingBox();
    expect(Math.abs(reference!.y-button!.y)).toBeLessThan(1);
    expect(Math.abs(reference!.height-button!.height)).toBeLessThan(1);
  }
});

function populatedProvider() {
  const state:any=structuredClone(fixture);
  state.provider_balance={data:{pending_payout_microusd:'90000000',available_payout_microusd:'65500001',available_payout_mmx_atomic:'12250000',on_the_way_mmx_atomic:'8002000',waiting_for_exchange_rate:false,held_microusd:'24499999',on_the_way_microusd:'40010000',sla_settlement_pending:false,payout_address:address},error:null};
  state.payouts={data:[{payout_id:'d991d038-bbfc-4a9b-82dd-0d1cf33281b7',destination_address:address,amount_microusd:'40010000',amount_mmx_atomic:'200050000',state:'submitted',chain_transaction_id:'a'.repeat(64),requested_at:'2026-10-07T00:00:00Z',waiting_reason:null}],error:null};
  return state;
}

for (const mode of [
  {theme:'light',scheme:'dark'}, {theme:'dark',scheme:'light'},
  {theme:'system',scheme:'light'}, {theme:'system',scheme:'dark'},
] as const) test(`custom desktop surfaces follow ${mode.theme} theme with ${mode.scheme} system colors`,async({page})=>{
  await mkdir(shots,{recursive:true});
  await page.emulateMedia({colorScheme:mode.scheme});
  const state=populatedProvider(); state.settings.theme=mode.theme;
  await openDesktop(page,state);
  await expect(page.locator('#main h1')).toBeVisible();
  const values=await page.evaluate(()=>{
    const css=(selector:string)=>getComputedStyle(document.querySelector(selector)!);
    const reference=document.createElement('div');
    reference.style.cssText='background:var(--color-selected-surface);border:var(--rule-signal) solid var(--color-accent);height:var(--bar-height);';
    document.body.append(reference);
    const expected=getComputedStyle(reference),panel=css('.balance-block'),section=css('.section'),nav=css('[aria-current=page]');
    const result={panel:[panel.backgroundColor,panel.borderRadius,panel.borderTopWidth],section:[section.backgroundColor,section.borderRadius,section.borderTopWidth],nav:[nav.backgroundColor,nav.borderLeftColor,nav.borderLeftWidth],selected:[expected.backgroundColor,expected.borderLeftColor,expected.borderLeftWidth],bar:css('.desktop-bar').height,barToken:expected.height,titleSize:parseFloat(css('.page-top h1').fontSize),sectionTitleSize:parseFloat(css('.section-title').fontSize),titleWeight:Number(css('.page-top h1').fontWeight),scheme:css('html').colorScheme};
    reference.remove(); return result;
  });
  expect(values.panel).toEqual(values.section);
  expect(values.nav).toEqual(values.selected);
  expect(values.bar).toBe(values.barToken);
  expect(values.titleSize).toBeGreaterThan(values.sectionTitleSize);
  expect(values.titleWeight).toBeLessThan(700);
  // Opposite OS preferences verify explicit selection wins; system tracks the OS.
  expect(values.scheme).toBe(mode.theme==='system' ? mode.scheme : mode.theme);
  if(mode.theme!=='system') await page.screenshot({animations:'disabled',path:`${shots}/theme-${mode.theme}-home.png`,fullPage:true});
  await page.getByRole('link',{name:'Wallet',exact:true}).click();
  await expect(page.getByLabel('Recipient address',{exact:true})).toBeVisible();
  await page.mouse.move(0,0);
  const controls=await page.evaluate(()=>{
    const css=(selector:string)=>getComputedStyle(document.querySelector(selector)!);
    const input=css('#target'),button=css('#send-form .btn'),tab=css('[role=tab][aria-selected=true]'),nav=css('[aria-current=page]');
    return {input:[input.height,input.borderRadius],button:[button.height,button.borderRadius],tab:[tab.backgroundColor,tab.borderBottomColor,tab.borderBottomWidth],nav:[nav.backgroundColor,nav.borderLeftColor,nav.borderLeftWidth]};
  });
  expect(controls.input).toEqual(controls.button);
  expect(controls.tab).toEqual(controls.nav);
  if(mode.theme!=='system') {
    for(const hash of ['wallet','account','payouts','settings']) {
      await page.goto('/#'+hash);
      await expect(page.locator('#main h1')).toBeVisible();
      await page.screenshot({animations:'disabled',path:`${shots}/theme-${mode.theme}-${hash}.png`,fullPage:true});
    }
  }
  await page.getByRole('link',{name:'Overview',exact:true}).click();
  // Top-ups exercise read-only controls as well as the payment review.
  await page.getByRole('button',{name:'Add funds',exact:true}).click();
  const readonly=await page.locator('#target').evaluate(node=>({readonly:(node as HTMLInputElement).readOnly,bg:getComputedStyle(node).backgroundColor,radius:getComputedStyle(node).borderRadius}));
  expect(readonly.readonly).toBe(true);
  expect(readonly.radius).toBe(controls.input[1]);
  expect(readonly.bg).not.toBe(values.panel[0]);
  await page.getByLabel('Amount in MMX',{exact:true}).fill('0.000001');
  await page.getByRole('button',{name:'Review payment',exact:true}).click();
  const modal=await page.getByRole('dialog').evaluate(node=>{
    const expected=document.createElement('div'); expected.style.background='var(--color-solid)'; node.append(expected);
    const result={bg:getComputedStyle(node).backgroundColor,toast:getComputedStyle(document.querySelector('#toast')!).backgroundColor,expected:getComputedStyle(expected).backgroundColor,radius:getComputedStyle(node).borderRadius}; expected.remove(); return result;
  });
  expect(modal.bg).toBe(modal.expected);
  expect(modal.toast).toBe(modal.expected);
  expect(modal.bg).toMatch(/^rgb\(/);
  expect(modal.radius).toBe(values.panel[1]);
  await expect(page.getByRole('button',{name:'Confirm and send',exact:true})).toBeInViewport();
  if(mode.theme!=='system') await page.screenshot({animations:'disabled',path:`${shots}/theme-${mode.theme}-payment.png`});
});

test('all five populated views fit the minimum window and setup keeps the shared panel shape',async({page})=>{
  await mkdir(shots,{recursive:true});
  await page.setViewportSize({width:360,height:820});
  await openDesktop(page,populatedProvider());
  for(const hash of ['home','wallet','account','payouts','settings']) {
    await page.goto('/#'+hash);
    await expect(page.locator('#main h1')).toBeVisible();
    expect(await page.evaluate(()=>document.documentElement.scrollWidth),hash).toBeLessThanOrEqual(360);
    expect(await page.locator('[aria-current=page]').evaluate(node=>getComputedStyle(node).borderBottomWidth)).toBe('2px');
    await page.screenshot({animations:'disabled',path:`${shots}/minimum-${hash}.png`,fullPage:true});
  }
  const setup:any=structuredClone(fixture); setup.wallet=null; setup.keys={data:null,error:null}; setup.account={data:null,error:null};
  await page.setViewportSize({width:1180,height:820});
  await openDesktop(page,setup);
  await expect(page.getByRole('heading',{name:'A place for your MMX.',exact:true})).toBeVisible();
  const panels=await page.locator('.setup-step,.balance-block').evaluateAll(nodes=>nodes.map(node=>({radius:getComputedStyle(node).borderRadius,border:getComputedStyle(node).borderTopWidth})));
  expect(panels.every(panel=>panel.radius===panels[0].radius && panel.border==='1px')).toBe(true);
  await page.screenshot({animations:'disabled',path:`${shots}/setup-missing-wallet.png`,fullPage:true});
});

test('review the account page SSH keys at wide and minimum windows in both themes',async({page})=>{
  await mkdir(shots,{recursive:true});
  for (const theme of ['light','dark']) {
    for (const [width,height] of [[1440,900],[760,700]]) {
      const state=structuredClone(fixture); state.settings.theme=theme;
      await openDesktop(page,state);
      await page.setViewportSize({width,height});
      await page.goto('/#account');
      const section=page.locator('section',{has:page.getByRole('heading',{name:'SSH keys',exact:true})});
      await expect(section).toBeVisible();
      await section.scrollIntoViewIfNeeded();
      await page.getByLabel('Label',{exact:true}).fill('Laptop');
      await page.getByLabel('Public key').fill('ssh-dss AAAA');
      await page.getByRole('button',{name:'Add key'}).click();
      await page.screenshot({animations:'disabled',path:`${shots}/ssh-keys-${theme}-${width}.png`});
      const overflow=await page.evaluate(()=>document.documentElement.scrollWidth);
      expect(overflow,`${theme} at ${width}px`).toBeLessThanOrEqual(width);
      await section.getByRole('button',{name:'Remove'}).first().click();
      await page.screenshot({animations:'disabled',path:`${shots}/ssh-key-remove-${theme}-${width}.png`});
    }
  }
});
