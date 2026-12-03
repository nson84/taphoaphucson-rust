import { randomUUID } from 'node:crypto'
import { existsSync, readFileSync } from 'node:fs'
import { resolve } from 'node:path'

const emptyPage = { content: [], totalPages: 0, totalElements: 0 }
const emptySummary = { customers: [], totalUnpaid: 0, customerCount: 0, totalPages: 0 }
const sampleProducts = [
  { id: 1, sku: 'MAU-01', barcode: '2000000010015', name: 'Bánh quy mẫu', unit: 'Gói', sellPrice: 7000, costPrice: 5000, stockQty: 30, active: true },
  { id: 2, sku: 'MAU-02', barcode: '2000000010022', name: 'Kẹo trái cây mẫu', unit: 'Gói', sellPrice: 5000, costPrice: 3000, stockQty: 30, active: true },
]
const previewResponses = new Map([
  ['/api/summary', emptySummary],
  ['/api/trash', emptySummary],
  ['/api/customers', emptyPage],
  ['/api/sales', emptyPage],
  ['/api/settings/inventory', { enabled: false, threshold: 10, lowStockCount: 0 }],
])

function productPage(products, params) {
  const query = (params.get('q') ?? '').trim().toLowerCase()
  const codeType = params.get('codeType') || 'all'
  const size = Math.min(100, Math.max(1, Number.parseInt(params.get('size'), 10) || 20))
  const page = Math.max(0, Number.parseInt(params.get('page'), 10) || 0)
  const matches = products.filter(product => {
    if (params.get('activeOnly') === 'true' && !product.active) return false
    const real = product.realBarcode ?? true
    const filters = { all: true, real, fake: !real, nobarcode: product.hasPhysicalBarcode === false, nocost: product.costPrice === 0, barname: /^\d{8,}/.test(product.name) }
    return filters[codeType] && [product.name, product.barcode, product.sku].some(value => value?.toLowerCase().includes(query))
  })
  return {
    content: matches.slice(page * size, (page + 1) * size),
    totalPages: Math.ceil(matches.length / size),
    totalElements: matches.length,
  }
}

function json(response, status, body) {
  response.writeHead(status, {
    'Content-Type': 'application/json; charset=utf-8',
    'Cache-Control': 'no-store',
  })
  response.end(JSON.stringify(body))
}

export function webPreviewApi() {
  const sessions = new Set()

  return {
    name: 'phuc-son-web-preview',
    configureServer(server) {
      const catalogPath = resolve(server.config.root, '../be/data/web-catalog.json')
      const products = existsSync(catalogPath) ? JSON.parse(readFileSync(catalogPath, 'utf8')) : sampleProducts
      server.middlewares.use('/api', async (request, response) => {
        const { pathname, searchParams } = new URL(`/api${request.url}`, 'http://localhost')

        if (request.method === 'POST' && pathname === '/api/auth/login') {
          let body = ''
          let credentials
          try {
            for await (const chunk of request) {
              body += chunk
              if (body.length > 4096) return json(response, 413, { message: 'Yêu cầu quá dài' })
            }
            credentials = JSON.parse(body)
          } catch {
            return json(response, 400, { message: 'Yêu cầu đăng nhập không hợp lệ' })
          }
          if (credentials?.username !== 'admin' || credentials?.password !== '123456') {
            return json(response, 401, { message: 'Sai tên đăng nhập hoặc mật khẩu' })
          }
          const token = randomUUID()
          sessions.add(token)
          return json(response, 200, { token, username: 'admin' })
        }

        const token = /^Bearer (.+)$/.exec(request.headers.authorization ?? '')?.[1]
        if (!sessions.has(token)) {
          return json(response, 401, { message: 'Phiên xem thử đã hết hạn. Vui lòng đăng nhập lại.' })
        }

        if (request.method === 'POST' && pathname === '/api/auth/logout') {
          sessions.delete(token)
          response.writeHead(204).end()
          return
        }

        if (request.method === 'GET' && previewResponses.has(pathname)) {
          return json(response, 200, previewResponses.get(pathname))
        }

        if (request.method === 'GET' && pathname === '/api/products') {
          return json(response, 200, productPage(products, searchParams))
        }

        const productPath = /^\/api\/products\/(?:(by-barcode)\/([^/]+)|(\d+))$/.exec(pathname)
        if (request.method === 'GET' && productPath) {
          const [, byBarcode, barcode, id] = productPath
          const code = byBarcode ? decodeURIComponent(barcode) : null
          const product = products.find((item) => byBarcode ? item.barcode === code || item.sku === code : String(item.id) === id)
          return product
            ? json(response, 200, product)
            : json(response, 404, { message: 'Không tìm thấy hàng hóa' })
        }

        return json(response, 404, { message: 'Chức năng này cần chạy trong ứng dụng desktop.' })
      })
    },
  }
}
