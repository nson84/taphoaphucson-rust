const integerFormat = new Intl.NumberFormat('en-US')

function hundredths(value) {
  const match = /^(-?)(\d+)(?:\.(\d{1,2}))?$/.exec(String(value ?? 0))
  if (!match) throw new TypeError('Số tiền báo cáo không hợp lệ')
  const amount = BigInt(match[2]) * 100n + BigInt((match[3] || '').padEnd(2, '0'))
  return match[1] ? -amount : amount
}

export function formatReportMoney(value) {
  const amount = typeof value === 'bigint' ? value : hundredths(value)
  const absolute = amount < 0n ? -amount : amount
  const fraction = absolute % 100n
  return `${amount < 0n ? '-' : ''}${integerFormat.format(absolute / 100n)}${fraction ? '.' + String(fraction).padStart(2, '0') : ''} đ`
}

export function aggregateRows(byDay, group) {
  const map = new Map()
  for (const row of byDay || []) {
    const key = group === 'day' ? row.date : String(row.date).slice(0, group === 'month' ? 7 : 4)
    if (!key) continue
    const result = map.get(key) || { key, label: key, revenue: 0n, cost: 0n, profit: 0n, saleCount: 0 }
    result.revenue += hundredths(row.revenue)
    result.cost += hundredths(row.cost)
    result.profit = result.revenue - result.cost
    result.saleCount += Number(row.saleCount) || 0
    map.set(key, result)
  }
  return Array.from(map.values()).sort((a, b) => a.key.localeCompare(b.key))
}
