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
test('a new instance\'s charges price traffic per TB',()=>{
  const offering={instance_creation_charge_microusd:'10000',balance_reservation_microusd:'2000000',base_price_microusd_per_month:'5000000',full_utilization_price_microusd_per_month:'9000000',
    network_prices:[{gateway_tier:null,setup_fee_microusd:'0',gateway_base_charge_microusd_per_month:'1000000',combined_microusd_per_tib:'5000000'},{gateway_tier:'dedicated',setup_fee_microusd:'3000000',combined_microusd_per_tib:'7500000'}]};
  assert.deepEqual(offeringPriceFacts(offering,{}),[
    ['Creation charge','$0.01'],['Balance reserved','$2.00'],['Base / 30-day month','$5.00'],['At full CPU use / month','$9.00'],['Gateway base / month','$1.00'],['Traffic / TB','$5.00'],
  ]);
  const dedicated=offeringPriceFacts(offering,{gateway_tier:'dedicated'});
  assert.deepEqual(dedicated[1],['Setup fee','$3.00']);
  assert.deepEqual(dedicated.at(-1),['Traffic / TB','$7.50']);
});
test('a larger root disk is named with its extra and counted in the charges',()=>{
  const GiB=2**30;
  const offering={root_disk_bytes:80*GiB,instance_creation_charge_microusd:'10000',balance_reservation_microusd:'2000000',base_price_microusd_per_month:'5000000',full_utilization_price_microusd_per_month:'9000000',
    root_disk_options:[{root_disk_bytes:160*GiB,extra_microusd_per_month:'1050000',extra_reservation_microusd:'50000'}],network_prices:[{gateway_tier:null,gateway_base_charge_microusd_per_month:'0',combined_microusd_per_tib:'5000000'}]};
  const larger=offeringPriceFacts(offering,{root_disk_bytes:160*GiB});
  assert.deepEqual(larger.slice(0,5),[['Disk','160 GiB · +$1.05/month'],['Creation charge','$0.01'],['Balance reserved','$2.05'],['Base / 30-day month','$6.05'],['At full CPU use / month','$10.05']]);
  assert.deepEqual(offeringPriceFacts(offering,{root_disk_bytes:80*GiB}),offeringPriceFacts(offering,{}));
  // No host has room for it any more.
  assert.deepEqual(offeringPriceFacts(offering,{root_disk_bytes:320*GiB}).slice(0,4),[['Disk','320 GiB · —'],['Creation charge','$0.01'],['Balance reserved','—'],['Base / 30-day month','—']]);
});
