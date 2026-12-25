/** Keep chain amounts and micro-USD out of floating point arithmetic. */
export function usd(value: string | number | undefined | null): string {
  if (value == null) return '—';
  const n = BigInt(value); const sign = n < 0n ? '−' : ''; const a = n < 0n ? -n : n;
  const cents = (a + 5_000n) / 10_000n;
  return sign + '$' + (cents / 100n).toLocaleString('en-US') + '.' + (cents % 100n).toString().padStart(2, '0');
}
export function usdExact(value: string | number | bigint | undefined | null): string {
  if (value == null) return '—';
  const n = BigInt(value), a = n < 0n ? -n : n;
  const fraction = (a % 1_000_000n).toString().padStart(6, '0').replace(/0+$/, '').padEnd(2, '0');
  return (n < 0n ? '−' : '') + '$' + (a / 1_000_000n).toLocaleString('en-US') + '.' + fraction;
}
/** An exchange rate decimal exactly: no float, trailing zeros trimmed to two decimals. */
export function usdRate(value: unknown): string {
  if (typeof value !== 'string' || !/^\d+(?:\.\d+)?$/.test(value)) return '—';
  const [whole, fraction = ''] = value.split('.');
  return '$' + BigInt(whole).toLocaleString('en-US') + '.' + fraction.replace(/0+$/, '').padEnd(2, '0');
}
export function mmx(atomic: string | number | bigint, decimals = 6): string {
  const n = BigInt(atomic), base = 10n ** BigInt(decimals);
  const fraction = (n % base).toString().padStart(decimals, '0').replace(/0+$/, '');
  return (n / base).toString() + (fraction ? '.' + fraction : '');
}
function positiveDecimal(value: unknown, decimals: number): { units: bigint; scale: bigint } | null {
  if (typeof value !== 'string' || value.length > 40 || !/^\d+(?:\.\d+)?$/.test(value)) return null;
  const [whole, fraction = ''] = value.split('.');
  if (fraction.length > decimals) return null;
  const scale = 10n ** BigInt(fraction.length), units = BigInt(whole) * scale + BigInt(fraction || '0');
  return units > 0n ? { units, scale } : null;
}
/** Match settlement's floor to micro-USD and payout preparation's floor to atomic MMX. */
export function topUpUsd(amount: unknown, rate: unknown): string | null {
  const mmxAmount = positiveDecimal(amount, 6), quote = positiveDecimal(rate, 18);
  if (!mmxAmount || !quote) return null;
  return usdExact(mmxAmount.units * 1_000_000n * quote.units / (mmxAmount.scale * quote.scale));
}
export function memoBytes(text: string): number { return new TextEncoder().encode(text).length; }
export function escape(text: unknown): string { return String(text ?? '').replace(/[&<>"']/g, c => ({ '&':'&amp;', '<':'&lt;', '>':'&gt;', '"':'&quot;', "'":'&#39;' }[c]!)); }
/** The larger root disk the operation names, with what it adds to the offering's charges: null for the offering's own disk, no option once no host has room for it. */
function chosenDisk(offering: any, operation: any): { gib: string, option: any } | null {
  const bytes = operation.root_disk_bytes ?? null;
  if (bytes === null || bytes === offering.root_disk_bytes) return null;
  return { gib: `${bytes / 2 ** 30} GiB`, option: (offering.root_disk_options || []).find((o: any) => o.root_disk_bytes === bytes) };
}
/** A new instance's charges as label and value, the setup fee only when there is one, the disk only when it is larger than the offering's. Traffic is priced per TB (10^12 bytes) in the `_per_tib` field. */
export function offeringPriceFacts(offering: any, operation: any): [string, string][] {
  const network = (offering.network_prices || []).find((p: any) => p.gateway_tier === (operation.gateway_tier ?? null));
  const disk = chosenDisk(offering, operation), extra = disk?.option?.extra_microusd_per_month;
  const withDisk = (value: string | number | null | undefined, added: unknown) => !disk ? usdExact(value)
    : /^\d+$/.test(String(value ?? '')) && /^\d+$/.test(String(added ?? '')) ? usdExact(String(BigInt(String(value)) + BigInt(String(added)))) : usdExact(null);
  return [
    ...(disk ? [['Disk', disk.option ? `${disk.gib} · +${usdExact(extra)}/month` : `${disk.gib} · ${usdExact(null)}`] as [string, string]] : []),
    ['Creation charge', usdExact(offering.instance_creation_charge_microusd)],
    ...(/^[1-9]\d*$/.test(String(network?.setup_fee_microusd ?? '')) ? [['Setup fee', usdExact(network.setup_fee_microusd)] as [string, string]] : []),
    ['Balance reserved', withDisk(offering.balance_reservation_microusd, disk?.option?.extra_reservation_microusd)],
    ['Base / 30-day month', withDisk(offering.base_price_microusd_per_month, extra)],
    ['At full CPU use / month', withDisk(offering.full_utilization_price_microusd_per_month, extra)],
    ['Gateway base / month', usdExact(network?.gateway_base_charge_microusd_per_month)],
    ['Traffic / TB', usdExact(network?.combined_microusd_per_tib)],
  ];
}
