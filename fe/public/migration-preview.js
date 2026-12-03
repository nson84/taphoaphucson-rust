const form = document.querySelector('#login')
const logout = document.querySelector('#logout')
const changePin = document.querySelector('#change-pin')
const status = document.querySelector('#status')
const summary = document.querySelector('#summary')
const summaryFilter = document.querySelector('#summary-filter')
const summaryStatus = document.querySelector('#summary-status')
const balances = document.querySelector('#balances')
const previousPage = document.querySelector('#previous-page')
const nextPage = document.querySelector('#next-page')
const invoke = window.__TAURI__?.core.invoke
let token
let currentPage = 0
let currentQuery = ''
let requestSequence = 0
const formatWhole = new Intl.NumberFormat('vi-VN')

function formatMoney(value) {
  const cents = BigInt(value)
  const whole = cents / 100n
  const remainder = cents % 100n
  const absolute = remainder < 0n ? -remainder : remainder
  const sign = cents < 0n && whole === 0n ? '-' : ''
  return `${sign}${formatWhole.format(whole)}${absolute ? ',' + String(absolute).padStart(2, '0') : ''} đ`
}

async function loadSummary(page) {
  const id = ++requestSequence
  summaryStatus.textContent = 'Đang tải công nợ…'
  previousPage.disabled = true
  nextPage.disabled = true
  try {
    const data = await invoke('preview_summary', { token, query: currentQuery, page })
    if (id !== requestSequence) return
    currentPage = data.page
    const rows = data.customers.map((customer) => {
      const row = document.createElement('tr')
      for (const value of [customer.name, customer.parentName ?? '', customer.company ? 'Công ty' : 'Cá nhân', formatMoney(customer.balance)]) {
        row.insertCell().textContent = value
      }
      return row
    })
    balances.tBodies[0].replaceChildren(...rows)
    balances.hidden = rows.length === 0
    summaryStatus.textContent = `Tổng nợ ${formatMoney(data.totalUnpaid)} · ${data.customerCount} khách khớp bộ lọc`
    previousPage.disabled = currentPage === 0
    nextPage.disabled = currentPage + 1 >= data.totalPages
  } catch (error) {
    if (id !== requestSequence) return
    balances.hidden = true
    summaryStatus.textContent = String(error)
  }
}

summaryFilter.addEventListener('submit', (event) => {
  event.preventDefault()
  currentQuery = summaryFilter.elements.query.value
  if (token) void loadSummary(0)
})
previousPage.addEventListener('click', () => void loadSummary(currentPage - 1))
nextPage.addEventListener('click', () => void loadSummary(currentPage + 1))

if (!invoke) {
  form.hidden = true
  status.textContent = 'Mở file chạy Tauri để đăng nhập.'
}

form.addEventListener('submit', async (event) => {
  event.preventDefault()
  const submit = form.querySelector('button')
  if (!invoke || submit.disabled) return
  submit.disabled = true
  const fields = new FormData(form)
  form.elements.password.value = ''
  try {
    token = await invoke('preview_login', {
      username: fields.get('username'),
      password: fields.get('password'),
    })
    const username = await invoke('preview_username', { token })
    status.textContent = `Đã đăng nhập: ${username}`
    form.hidden = true
    logout.hidden = false
    changePin.hidden = false
    summary.hidden = false
    currentQuery = ''
    summaryFilter.reset()
    void loadSummary(0)
    logout.focus()
  } catch (error) {
    if (token) await invoke('preview_logout', { token }).catch(() => {})
    token = undefined
    status.textContent = String(error)
    form.elements.password.focus()
  } finally {
    submit.disabled = false
  }
})

logout.addEventListener('click', async () => {
  logout.disabled = true
  try {
    await invoke('preview_logout', { token })
    token = undefined
    logout.hidden = true
    changePin.hidden = true
    summary.hidden = true
    ++requestSequence
    balances.hidden = true
    balances.tBodies[0].replaceChildren()
    changePin.reset()
    form.hidden = false
    status.textContent = 'Đã đăng xuất.'
    form.elements.username.focus()
  } catch (error) {
    status.textContent = String(error)
  } finally {
    logout.disabled = false
  }
})

changePin.addEventListener('submit', async (event) => {
  event.preventDefault()
  const submit = changePin.querySelector('button')
  if (!token || submit.disabled) return
  const fields = new FormData(changePin)
  changePin.reset()
  submit.disabled = true
  try {
    await invoke('preview_change_pin', {
      token,
      currentPin: fields.get('currentPin'),
      newPin: fields.get('newPin'),
    })
    status.textContent = 'Đã đổi mã PIN.'
  } catch (error) {
    status.textContent = String(error)
  } finally {
    submit.disabled = false
  }
})
