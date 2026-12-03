import { useEffect, useState } from 'react'
import { getToken } from '../../shared/api'
import { tauriInvoke } from '../../shared/tauriApi'

export default function R2BackupSettings() {
  const [configured, setConfigured] = useState(null)
  const [busy, setBusy] = useState(false)
  const [message, setMessage] = useState('')
  const [error, setError] = useState('')

  useEffect(() => {
    const invoke = tauriInvoke()
    if (!invoke) return
    invoke('preview_r2_configured', { token: getToken() || '' })
      .then(setConfigured)
      .catch((err) => setError(err?.message || String(err)))
  }, [])

  async function save(event) {
    event.preventDefault()
    const form = event.currentTarget
    const fields = new FormData(form)
    setBusy(true)
    setMessage('')
    setError('')
    try {
      await tauriInvoke()('preview_save_r2', {
        token: getToken() || '',
        pin: fields.get('pin'),
        credentials: {
          account: fields.get('account').trim(),
          bucket: fields.get('bucket').trim(),
          accessKeyId: fields.get('accessKeyId').trim(),
          secretAccessKey: fields.get('secretAccessKey').trim(),
        },
      })
      form.reset()
      setConfigured(true)
      setMessage('Đã lưu cấu hình. Bấm tạo bản sao lưu để kiểm tra gửi lên R2 ngay.')
    } catch (err) {
      setError(err?.message || String(err))
    } finally {
      form.elements.namedItem('pin').value = ''
      form.elements.namedItem('secretAccessKey').value = ''
      setBusy(false)
    }
  }

  return (
    <form className="form-section" onSubmit={save} autoComplete="off">
      <h3>Sao lưu lên Cloudflare R2</h3>
      <p className="muted">
        {configured === true && 'Đã lưu cấu hình R2. Dùng khóa đọc và ghi giới hạn cho bucket của cửa hàng.'}
        {configured === false && 'Chưa cấu hình R2. Bản sao lưu đang được giữ trên máy để gửi sau.'}
      </p>
      <div className="form-grid">
        <label className="field">
          <span className="field-label">Account ID</span>
          <input name="account" required maxLength={32} pattern="[0-9A-Fa-f]{32}" />
        </label>
        <label className="field">
          <span className="field-label">Bucket</span>
          <input name="bucket" required maxLength={63} />
        </label>
        <label className="field">
          <span className="field-label">Access Key ID</span>
          <input name="accessKeyId" required maxLength={128} />
        </label>
        <label className="field">
          <span className="field-label">Secret Access Key</span>
          <input name="secretAccessKey" type="password" required maxLength={128} autoComplete="new-password" />
        </label>
        <label className="field">
          <span className="field-label">Mã PIN xác nhận</span>
          <input name="pin" type="password" inputMode="numeric" pattern="[0-9]{4,8}" required maxLength={8} />
        </label>
      </div>
      <div className="form-actions">
        <button type="submit" disabled={busy}>{busy ? 'Đang lưu…' : 'Lưu cấu hình R2'}</button>
      </div>
      {error && <p className="error" role="alert">{error}</p>}
      {message && <p className="success" role="status">{message}</p>}
    </form>
  )
}
