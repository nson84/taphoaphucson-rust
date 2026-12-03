import assert from 'node:assert/strict'
import { test } from 'node:test'
import { aggregateRows, formatReportMoney } from './reportMoney.js'

const transactions = [
  { date: '2026-01-01', revenue: '90071992547409.93', cost: '90071992547410.10', saleCount: 1 },
  { date: '2026-01-31', revenue: '0.05', cost: '0.12', saleCount: 1 },
  { date: '2026-02-01', revenue: 1500, cost: 1000, saleCount: 2 },
]

test('day, month, and year totals keep cents beyond safe JavaScript integers', () => {
  const days = aggregateRows(transactions, 'day')
  const months = aggregateRows(transactions, 'month')
  const [year] = aggregateRows(transactions, 'year')
  assert.equal(formatReportMoney(days[0].profit), '-0.17 đ')
  assert.equal(formatReportMoney(months[0].revenue), '90,071,992,547,409.98 đ')
  assert.equal(formatReportMoney(months[0].profit), '-0.24 đ')
  assert.equal(formatReportMoney(year.profit), '499.76 đ')
  assert.equal(year.saleCount, 4)
})
