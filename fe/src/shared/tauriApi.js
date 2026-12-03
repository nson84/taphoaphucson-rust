export function tauriInvoke() {
  return window.__TAURI__?.core?.invoke
}

function asDong(value) {
  const cents = BigInt(value)
  const absolute = cents < 0n ? -cents : cents
  return `${cents < 0n ? '-' : ''}${absolute / 100n}.${String(absolute % 100n).padStart(2, '0')}`
}

function fromBalance(customer) {
  return { ...customer, balance: asDong(customer.balance) }
}

function fromDebt(debt) {
  return { ...debt, amount: asDong(debt.amount) }
}

function minorUnits(value) {
  const match = /^(\d+)(?:\.(\d{1,2}))?$/.exec(String(value))
  if (!match) throw new Error('Số tiền không hợp lệ')
  return (BigInt(match[1]) * 100n + BigInt((match[2] || '').padEnd(2, '0'))).toString()
}

function asId(value) {
  if (value == null) return null
  if (typeof value === 'number' && !Number.isSafeInteger(value)) {
    throw new Error('Mã dữ liệu vượt giới hạn chính xác')
  }
  return String(value)
}

function saleInput(body) {
  const { items, paidAmount, discountAmount, ...rest } = JSON.parse(body)
  return {
    ...rest,
    paidAmountMinor: minorUnits(paidAmount),
    discountAmountMinor: discountAmount == null ? null : minorUnits(discountAmount),
    items: items.map(({ productId, productUnitId, variantId, unitPrice, qty }) => ({
      productId: asId(productId),
      productUnitId: asId(productUnitId),
      variantId: asId(variantId),
      unitPriceMinor: unitPrice == null ? null : minorUnits(unitPrice),
      qty,
    })),
  }
}

function productInput(body) {
  const { units, variants, ...input } = JSON.parse(body)
  const money = (value) => value == null ? null : String(value)
  const priceFields = (row) => ({
    ...row, costPrice: money(row.costPrice), sellPrice: money(row.sellPrice),
  })
  return {
    ...priceFields(input),
    units: units?.map(priceFields),
    variants: variants?.map((variant) => ({ ...priceFields(variant), id: asId(variant.id) })),
  }
}

function imageContent(file) {
  if (!file?.size) throw new Error('Chưa chọn ảnh')
  if (file.size > 5 * 1024 * 1024) throw new Error('Ảnh tối đa 5MB')
  return new Promise((resolve, reject) => {
    const reader = new FileReader()
    reader.onload = () => resolve(String(reader.result).split(',', 2)[1])
    reader.onerror = () => reject(new Error('Không đọc được ảnh'))
    reader.readAsDataURL(file)
  })
}

export async function tauriApi(invoke, path, request, token) {
  const [route, query] = path.split('?', 2)
  const method = (request.method || 'GET').toUpperCase()
  const params = new URLSearchParams(query)
  const image = /^\/api\/products\/(\d+)(?:\/variants\/(\d+))?\/image$/.exec(route)
  if (image) {
    const args = { token: token ?? '', productId: image[1], variantId: image[2] ?? null }
    if (method === 'GET') return invoke('preview_product_image', args)
    if (method === 'DELETE') return invoke('preview_delete_product_image', args)
    if (method === 'POST') {
      return invoke('preview_save_product_image', { ...args, content: await imageContent(request.body?.get('file')) })
    }
  }
  switch (`${method} ${route}`) {
    case 'POST /api/auth/login': {
      const body = JSON.parse(request.body)
      const token = await invoke('preview_login', { username: body.username, password: body.password })
      const username = await invoke('preview_username', { token })
      return { token, username }
    }
    case 'POST /api/auth/logout':
      if (token) await invoke('preview_logout', { token })
      return null
    case 'PUT /api/profile/pin': {
      const { currentPin, newPin } = JSON.parse(request.body)
      await invoke('preview_change_pin', { token: token ?? '', currentPin, newPin })
      return null
    }
    case 'POST /api/profile/pin/verify': {
      const { pin } = JSON.parse(request.body)
      await invoke('preview_verify_pin', { token: token ?? '', pin })
      return null
    }
    case 'GET /api/settings/inventory':
      return invoke('preview_inventory', { token: token ?? '' })
    case 'GET /api/settings/backup/folder':
      return invoke('preview_backup_folder', { token: token ?? '' })
    case 'POST /api/settings/backup/download':
      return invoke('preview_make_backup', { token: token ?? '' })
    case 'GET /api/settings/backup/files':
      return invoke('preview_list_backups', { token: token ?? '' })
    case 'POST /api/settings/backup/stage': {
      const { filename, recoveryCode, fromR2 } = JSON.parse(request.body)
      return invoke('preview_stage_restore', {
        token: token ?? '', filename, ...(recoveryCode ? { recoveryCode } : {}), ...(fromR2 ? { fromR2: true } : {}),
      })
    }
    case 'POST /api/settings/backup/recovery-code': {
      const { pin } = JSON.parse(request.body)
      return invoke('preview_export_recovery_code', { token: token ?? '', pin })
    }
    case 'GET /api/card-products': {
      const cards = await invoke('preview_card_products', { token: token ?? '' })
      return cards.map((card) => ({ ...card, price: asDong(card.price) }))
    }
    case 'GET /api/settings/bank-qr':
      return invoke('preview_bank_qr', { token: token ?? '' })
    case 'PUT /api/settings/bank-qr': {
      const { bankBin, accountNo, accountName } = JSON.parse(request.body)
      return invoke('preview_bank_qr_update', { token: token ?? '', bankBin, accountNo, accountName })
    }
    case 'PUT /api/settings/inventory': {
      const { enabled, threshold } = JSON.parse(request.body)
      return invoke('preview_update_inventory', { token: token ?? '', enabled, threshold })
    }
    case 'GET /api/debts': {
      const data = await invoke('preview_search_debts', {
        token: token ?? '', query: params.get('q') || '', debtType: params.get('debtType') || null,
        page: Number(params.get('page') ?? 0), size: Number(params.get('size') ?? 20), sort: params.get('sort') || '',
      })
      return { ...data, content: data.content.map(fromDebt) }
    }
    case 'POST /api/debts':
      return invoke('preview_create_debt', { token: token ?? '', input: JSON.parse(request.body) })
    case 'POST /api/debts/pay-batch': {
      const { ids } = JSON.parse(request.body)
      return invoke('preview_pay_batch', { token: token ?? '', ids: ids.map(String) })
    }
    case 'GET /api/products':
      return invoke('preview_products', {
        token: token ?? '',
        options: {
          query: params.get('q') || '',
          activeOnly: params.get('activeOnly') === 'true',
          codeType: params.get('codeType') || '',
          page: Number(params.get('page') ?? 0),
          size: Number(params.get('size') ?? 20),
        },
      })
    case 'POST /api/products':
      return invoke('preview_create_product', { token: token ?? '', input: productInput(request.body) })
    case 'POST /api/products/quick':
      return invoke('preview_quick_product', { token: token ?? '', input: productInput(request.body) })
    case 'GET /api/products/code-stats':
      return invoke('preview_product_code_stats', { token: token ?? '' })
    case 'POST /api/products/fake-codes/delete':
      return invoke('preview_delete_fake_codes', { token: token ?? '', pin: JSON.parse(request.body).pin })
    case 'GET /api/products/barcode-check':
      return invoke('preview_product_barcode_check', {
        token: token ?? '',
        barcode: params.get('code') || '',
        excludeId: params.get('excludeId'),
      })
    case 'POST /api/sales':
      return invoke('preview_checkout', { token: token ?? '', input: saleInput(request.body) })
    case 'GET /api/sales':
      return invoke('preview_sales', {
        token: token ?? '',
        options: {
          query: params.get('q'),
          from: params.get('from'),
          to: params.get('to'),
          page: Number(params.get('page') ?? 0),
          size: Number(params.get('size') ?? 20),
        },
      })
    case 'GET /api/sales/report':
      return invoke('preview_sale_report', { token: token ?? '', from: params.get('from') || '', to: params.get('to') || '' })
    case 'GET /api/trash': {
      const data = await invoke('preview_trash', {
        token: token ?? '', query: params.get('q') || '',
        page: Number(params.get('page') ?? 0), size: Number(params.get('size') ?? 20),
        sort: params.get('sort') || 'amountDesc',
      })
      return { ...data, totalUnpaid: asDong(data.totalPaid), customers: data.customers.map(fromBalance) }
    }
    case 'GET /api/summary': {
      const data = await invoke('preview_summary', {
        token: token ?? '',
        query: params.get('q') || '',
        page: Number(params.get('page') ?? 0),
        options: {
          size: Number(params.get('size') ?? 20),
          sort: params.get('sort') || 'amountDesc',
          filterPersonal: params.get('filterPersonal') === 'true',
          filterCompany: params.get('filterCompany') === 'true',
        },
      })
      return {
        ...data,
        totalUnpaid: asDong(data.totalUnpaid),
        customers: data.customers.map(fromBalance),
      }
    }
    case 'POST /api/customers': {
      const { name, parentName, note } = JSON.parse(request.body)
      return fromBalance(await invoke('preview_create_customer', { token: token ?? '', name, parentName, note }))
    }
    case 'GET /api/customers': {
      const data = await invoke('preview_customers', {
        token: token ?? '',
        options: {
          query: params.get('q') || '',
          page: Number(params.get('page') ?? 0),
          size: Number(params.get('size') ?? 20),
          sort: params.get('sort') || '',
          nameOnly: params.get('nameOnly') === 'true',
          suggest: params.get('suggest') === 'true',
          filterPersonal: params.get('filterPersonal') === 'true',
          filterCompany: params.get('filterCompany') === 'true',
        },
      })
      return { ...data, content: data.content.map(fromBalance) }
    }
    default:
      if (method === 'POST' && /^\/api\/customers\/\d+\/debt-qr$/.test(route)) {
        const { amount } = JSON.parse(request.body)
        return invoke('preview_create_debt_qr', { token: token ?? '', id: route.split('/')[3], amount })
      }
      if (method === 'POST' && /^\/api\/debt-qr\/\d+\/mark-used$/.test(route)) {
        return invoke('preview_mark_debt_qr_used', { token: token ?? '', id: route.split('/')[3] })
      }
      if (method === 'PATCH' && /^\/api\/products\/\d+\/name$/.test(route)) {
        const { name } = JSON.parse(request.body)
        return invoke('preview_rename_product', { token: token ?? '', id: route.split('/')[3], name })
      }
      if (method === 'GET' && /^\/api\/products\/\d+\/name-suggestion$/.test(route)) {
        return invoke('preview_product_name_suggestion', { token: token ?? '', id: route.split('/')[3] })
      }
      if (method === 'PUT' && /^\/api\/products\/\d+$/.test(route)) {
        return invoke('preview_update_product', { token: token ?? '', id: route.split('/').at(-1), input: productInput(request.body) })
      }
      if (method === 'DELETE' && /^\/api\/products\/\d+$/.test(route)) {
        await invoke('preview_delete_product', { token: token ?? '', id: route.split('/').at(-1) })
        return null
      }
      if (method === 'POST' && /^\/api\/debts\/\d+\/unpay$/.test(route)) {
        const { pin } = JSON.parse(request.body)
        return fromDebt(await invoke('preview_unpay_debt', { token: token ?? '', id: route.split('/')[3], pin }))
      }
      if (method === 'DELETE' && /^\/api\/debts\/\d+$/.test(route)) {
        await invoke('preview_delete_debt', { token: token ?? '', id: route.split('/').at(-1) })
        return null
      }
      if (method === 'PUT' && /^\/api\/debts\/\d+$/.test(route)) {
        return fromDebt(await invoke('preview_update_debt', {
          token: token ?? '', id: route.split('/').at(-1), input: JSON.parse(request.body),
        }))
      }
      if (method === 'GET' && /^\/api\/sales\/\d+$/.test(route)) {
        return invoke('preview_sale', { token: token ?? '', id: route.split('/').at(-1) })
      }
      if (method === 'POST' && /^\/api\/sales\/\d+\/cancel$/.test(route)) {
        return invoke('preview_cancel_sale', { token: token ?? '', id: route.split('/')[3] })
      }
      if (method === 'POST' && /^\/api\/sales\/\d+\/replace$/.test(route)) {
        return invoke('preview_replace_sale', { token: token ?? '', id: route.split('/')[3], input: saleInput(request.body) })
      }
      if (method === 'GET' && route.startsWith('/api/products/by-barcode/')) {
        return invoke('preview_product_by_barcode', {
          token: token ?? '',
          barcode: decodeURIComponent(route.slice('/api/products/by-barcode/'.length)),
        })
      }
      if (method === 'GET' && /^\/api\/products\/\d+$/.test(route)) {
        return invoke('preview_product', { token: token ?? '', id: route.split('/').at(-1) })
      }
      if (method === 'POST' && /^\/api\/debts\/\d+\/pay$/.test(route)) {
        const body = request.body ? JSON.parse(request.body) : null
        return fromDebt(await invoke('preview_pay_debt', {
          token: token ?? '', id: route.split('/')[3],
          amount: body?.amount ?? null, cascadeRemainder: body?.cascadeRemainder === true,
        }))
      }
      if (method === 'POST' && /^\/api\/customers\/\d+\/pay-amount$/.test(route)) {
        const { amount } = JSON.parse(request.body)
        return invoke('preview_pay_customer', { token: token ?? '', id: route.split('/')[3], amount })
      }
      if (method === 'GET' && /^\/api\/debts\/\d+$/.test(route)) {
        return fromDebt(await invoke('preview_debt', { token: token ?? '', id: route.split('/').at(-1) }))
      }
      if (method === 'GET' && /^\/api\/customers\/\d+\/debts$/.test(route)) {
        const numeric = (key) => params.has(key) ? Number(params.get(key)) : null
        const data = await invoke('preview_customer_debts', {
          token: token ?? '',
          id: route.split('/')[3],
          options: {
            year: numeric('year'), month: numeric('month'), day: numeric('day'),
            paid: params.has('paid') ? params.get('paid') === 'true' : null,
            page: numeric('page') ?? 0, size: numeric('size') ?? 20,
            sort: params.get('sort') || 'dateDesc',
          },
        })
        return { ...data, content: data.content.map(fromDebt) }
      }
      if (method === 'GET' && /^\/api\/customers\/\d+$/.test(route)) {
        return fromBalance(await invoke('preview_customer', {
          token: token ?? '', id: route.split('/').at(-1), trashView: params.get('trashView') === 'true',
        }))
      }
      if (method === 'DELETE' && /^\/api\/customers\/\d+$/.test(route)) {
        await invoke('preview_delete_customer', { token: token ?? '', id: route.split('/').at(-1) })
        return null
      }
      if (method === 'PUT' && /^\/api\/customers\/\d+$/.test(route)) {
        const { name, parentName, note } = JSON.parse(request.body)
        return fromBalance(await invoke('preview_update_customer', {
          token: token ?? '', id: route.split('/').at(-1), name, parentName, note,
        }))
      }
      throw new Error('Chức năng này chưa có trong bản thử Rust.')
  }
}
