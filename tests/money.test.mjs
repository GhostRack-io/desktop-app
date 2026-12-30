import { test } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs/promises';
import ts from 'typescript';
const source = await fs.readFile(new URL('../src/money.ts',import.meta.url),'utf8');
const js = ts.transpileModule(source,{compilerOptions:{module:ts.ModuleKind.ESNext,target:ts.ScriptTarget.ES2022}}).outputText;
const { usd,usdExact,mmx,topUpUsd,usdRate,memoBytes,escape,offeringPriceFacts } = await import('data:text/javascript;base64,'+Buffer.from(js).toString('base64'));
test('money stays exact above the JavaScript integer boundary',()=>{
  assert.equal(mmx('9007199254740993'),'9007199254.740993');
  assert.equal(mmx('1'),'0.000001');
  assert.equal(usdExact('1954'),'$0.001954');
  assert.equal(usdExact('1000000'),'$1.00');
  assert.equal(usd('9007199254740993'),'$9,007,199,254.74');
  assert.equal(usd(-1235000),'−$1.24');
});
test('UTF-8 memo boundaries and unsafe display strings',()=>{
  assert.equal(memoBytes('é'.repeat(32)),64);
  assert.equal(memoBytes('🔑'.repeat(17)),68);
  assert.equal(escape('<img src=x onerror="bad">'), '&lt;img src=x onerror=&quot;bad&quot;&gt;');
});
test('funding estimates match exact settlement rounding',()=>{
  assert.equal(topUpUsd('2','0.2'),'$0.40');
  assert.equal(topUpUsd('0.000001','0.999999999999999999'),'$0.00');
  assert.equal(topUpUsd('9007199254.740993','1'),'$9,007,199,254.740993');
  for (const rate of [null,undefined,'','0','-1','NaN','1e-2','0.0000000000000000001','1.2.3']) {
    assert.equal(topUpUsd('2',rate),null);
  }
});
test('conversion rates print exactly without floating point',()=>{
  assert.equal(usdRate('5.000000000000000000'),'$5.00');
  assert.equal(usdRate('0.123456789012345678'),'$0.123456789012345678');
  assert.equal(usdRate('0.200000000000000000'),'$0.20');
  assert.equal(usdRate('1234.5'),'$1,234.50');
  assert.equal(usdRate(null),'—');
  assert.equal(usdRate('1e3'),'—');
});
test('a new instance displays the checked prices per month and per TB',()=>{
  const quote={creation:'10000',reservation:'2000000',base:'5000000',cpu:'9000000',gateway:'1000000',traffic:'5000000',disk_adjustment:'0',network:{setup_fee_microusd:'0'}};
  assert.deepEqual(offeringPriceFacts({}, {}, quote),[
    ['Creation charge','$0.01'],['Balance reserved','$2.00'],['Base / 30-day month','$5.00'],['At full CPU use / month','$9.00'],['Gateway base / month','$1.00'],['Traffic / TB','$5.00'],
  ]);
  const dedicated=offeringPriceFacts({}, {}, {...quote,traffic:'7500000',network:{setup_fee_microusd:'3000000'}});
  assert.deepEqual(dedicated[1],['Setup fee','$3.00']);
  assert.deepEqual(dedicated.at(-1),['Traffic / TB','$7.50']);
});
test('a discounted root disk shows the subtraction and controller-computed charges',()=>{
  const GiB=2**30;
  const offering={root_disk_bytes:80*GiB};
  const operation={root_disk_bytes:43*GiB};
  const quote={disk_adjustment:'-525001',creation:'10000',reservation:'2000000',base:'4474999',cpu:'8474999',gateway:'0',traffic:'5000000'};
  assert.deepEqual(offeringPriceFacts(offering,operation,quote).slice(0,5),[
    ['Disk','43 GiB · −$0.525001/month'],['Creation charge','$0.01'],['Balance reserved','$2.00'],['Base / 30-day month','$4.474999'],['At full CPU use / month','$8.474999'],
  ]);
  assert.deepEqual(offeringPriceFacts(offering,operation,null).slice(0,4),[['Disk','43 GiB · —'],['Creation charge','—'],['Balance reserved','—'],['Base / 30-day month','—']]);
});


test('restore approval rounds disk labels and keeps the exact price', () => {
  const standard = 6400 * 2 ** 20;
  assert.deepEqual(offeringPriceFacts({root_disk_bytes: standard}, {root_disk_bytes: 4800 * 2 ** 20}, {disk_adjustment: '-625000'})[0], ['Disk', '4.69 GiB · −$0.625/month']);
  for (const [mib, label] of [[460, '460 MiB'], [3277, '3.2 GiB'], [7040, '6.88 GiB'], [8756, '8.55 GiB'], [15840, '15.47 GiB'], [1572864, '1.5 TiB']]) {
    assert.deepEqual(offeringPriceFacts({root_disk_bytes: standard}, {root_disk_bytes: mib * 2 ** 20}, null)[0], ['Disk', label + ' · —']);
  }
});
