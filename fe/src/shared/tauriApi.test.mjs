import assert from 'node:assert/strict'
import { test } from 'node:test'
import { tauriApi } from './tauriApi.js'

test('summary carries filters and preserves exact balances across IPC', async () => {
  const invoke = async (command, args) => {
    assert.equal(command, 'preview_summary')
    assert.equal(args.token, 'session')
    assert.equal(args.page, 2)
    assert.equal(args.options.filterCompany, true)
    return {
      totalUnpaid: '9007199254740993',
      customers: [{ id: '42', balance: '105050' }],
    }
  }
  const result = await tauriApi(invoke, '/api/summary?page=2&filterCompany=true', {}, 'session')
  assert.equal(result.totalUnpaid, '90071992547409.93')
  assert.deepEqual(result.customers, [{ id: '42', balance: '1050.50' }])
})

test('unimplemented routes never fall back to backend calls', async () => {
  await assert.rejects(
    () => tauriApi(() => assert.fail('Unexpected IPC'), '/api/products/import', { method: 'POST' }, 'session'),
    /chưa có/,
  )
})

test('global debt search preserves filters and exact serialized amounts', async () => {
  const result = await tauriApi(async (command, args) => {
    assert.equal(command, 'preview_search_debts')
    assert.deepEqual(args, { token: 'session', query: 'Khách', debtType: 'COMPANY', page: 1, size: 5, sort: 'amountAsc' })
    return { content: [{ id: '9007199254740993', amount: '100001' }] }
  }, '/api/debts?q=Kh%C3%A1ch&debtType=COMPANY&page=1&size=5&sort=amountAsc', {}, 'session')
  assert.deepEqual(result.content, [{ id: '9007199254740993', amount: '1000.01' }])
})

test('customer debt list and payment keep identifiers exact', async () => {
  const id = '9007199254740993'
  const invoke = async (command, args) => {
    assert.equal(args.token, 'session')
    if (command === 'preview_customer_debts') {
      assert.equal(args.id, id)
      assert.equal(args.options.paid, false)
      return { content: [{ id, amount: '150000' }] }
    }
    assert.equal(command, 'preview_pay_batch')
    assert.deepEqual(args.ids, [id])
  }
  const page = await tauriApi(invoke, `/api/customers/${id}/debts?paid=false`, {}, 'session')
  assert.deepEqual(page.content, [{ id, amount: '1500.00' }])
  await tauriApi(invoke, '/api/debts/pay-batch', { method: 'POST', body: JSON.stringify({ ids: [id] }) }, 'session')
})

test('checkout and replacement pass the same idempotency key and exact amounts', async () => {
  const body = JSON.stringify({
    paymentMethod: 'TRANSFER',
    paidAmount: '90071992547409.93',
    discountAmount: '0.50',
    clientRequestId: 'fixture-sale-001',
    items: [{ productId: '9007199254740993', variantId: '7', qty: 2, unitPrice: '5250.50' }],
  })
  const checks = []
  const invoke = async (command, args) => {
    checks.push([command, args.id])
    assert.equal(args.input.clientRequestId, 'fixture-sale-001')
    assert.equal(args.input.paidAmountMinor, '9007199254740993')
    assert.equal(args.input.discountAmountMinor, '50')
    assert.deepEqual(args.input.items[0], {
      productId: '9007199254740993', productUnitId: null, variantId: '7', qty: 2, unitPriceMinor: '525050',
    })
  }
  await tauriApi(invoke, '/api/sales', { method: 'POST', body }, 'session')
  await tauriApi(invoke, '/api/sales/56/replace', { method: 'POST', body }, 'session')
  assert.deepEqual(checks, [['preview_checkout', undefined], ['preview_replace_sale', '56']])
  await assert.rejects(
    () => tauriApi(invoke, '/api/sales', { method: 'POST', body: body.replace('5250.50', '5250.501') }, 'session'),
    /không hợp lệ/,
  )
})

test('quick product and rename preserve decimals and string IDs', async () => {
  const requests = []
  const invoke = async (command, args) => requests.push([command, args])
  await tauriApi(invoke, '/api/products/quick', {
    method: 'POST',
    body: JSON.stringify({ name: 'Hàng thử', sellPrice: 1500, costPrice: '950.15' }),
  }, 'session')
  await tauriApi(invoke, '/api/products/9007199254740993/name', {
    method: 'PATCH',
    body: JSON.stringify({ name: 'Tên mới' }),
  }, 'session')
  assert.equal(requests[0][0], 'preview_quick_product')
  assert.equal(requests[0][1].input.sellPrice, '1500')
  assert.equal(requests[0][1].input.costPrice, '950.15')
  assert.deepEqual(requests[1], [
    'preview_rename_product', { token: 'session', id: '9007199254740993', name: 'Tên mới' },
  ])
})

test('backups send only the selected archive basename and session', async () => {
  const filename = 'phuc-son-20261127-100000-fixture.psbak'
  const result = await tauriApi(async (command, args) => {
    assert.equal(command, 'preview_stage_restore')
    assert.deepEqual(args, { filename, token: 'session' })
    return 'fixture-stage'
  }, '/api/settings/backup/stage', { method: 'POST', body: JSON.stringify({ filename }) }, 'session')
  assert.equal(result, 'fixture-stage')
  await tauriApi(async (command, args) => {
    assert.equal(command, 'preview_stage_restore')
    assert.deepEqual(args, { filename, token: 'session', fromR2: true })
  }, '/api/settings/backup/stage', {
    method: 'POST', body: JSON.stringify({ filename, fromR2: true }),
  }, 'session')
})
