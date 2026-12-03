import { useEffect, useState } from 'react'
import { useNavigate } from 'react-router-dom'
import { useAuth } from './AuthContext'
import { tauriInvoke } from '../../shared/tauriApi'

function EyeIcon({ open }) {
  if (open) {
    return (
      <svg className="auth-eye-icon" viewBox="0 0 24 24" aria-hidden="true" fill="none">
        <path
          d="M3 3l18 18M10.6 10.7a2.5 2.5 0 0 0 3.5 3.5M9.9 5.3A10.4 10.4 0 0 1 12 5c5.2 0 9.3 3.2 11 7-.5 1.2-1.3 2.3-2.3 3.3M6.7 6.7C4.5 8 2.9 9.8 2 12c1.7 3.8 5.8 7 11 7 1.5 0 2.9-.3 4.2-.8"
          stroke="currentColor"
          strokeWidth="1.8"
          strokeLinecap="round"
          strokeLinejoin="round"
        />
      </svg>
    )
  }
  return (
    <svg className="auth-eye-icon" viewBox="0 0 24 24" aria-hidden="true" fill="none">
      <path
        d="M2 12c1.7-3.8 5.8-7 11-7s9.3 3.2 11 7c-1.7 3.8-5.8 7-11 7S3.7 15.8 2 12z"
        stroke="currentColor"
        strokeWidth="1.8"
        strokeLinejoin="round"
      />
      <circle cx="12" cy="12" r="3" stroke="currentColor" strokeWidth="1.8" />
    </svg>
  )
}

export default function LoginPage() {
  const { login, resetLocalSession } = useAuth()
  const navigate = useNavigate()
  const [username, setUsername] = useState(() => tauriInvoke() ? '' : 'admin')
  const [password, setPassword] = useState(() => tauriInvoke() ? '' : '123456')
  const [showPassword, setShowPassword] = useState(false)
  const [error, setError] = useState('')
  const [loading, setLoading] = useState(false)
  const [setup, setSetup] = useState(() => tauriInvoke() ? null : false)
  const [restoreFolder, setRestoreFolder] = useState('')
  const [restoreFromR2, setRestoreFromR2] = useState(false)
  const [restoredProfile, setRestoredProfile] = useState('')
  const [profileSelected, setProfileSelected] = useState(false)

  // Token cũ/hết hạn vẫn khiến isAuthenticated=true → trước đây đá về / rồi API 403
  useEffect(() => {
    resetLocalSession()
    const invoke = tauriInvoke()
    if (!invoke) return
    let active = true
    invoke('preview_setup_available')
      .then((available) => { if (active) setSetup(available) })
      .catch(() => {
        if (active) {
          setError('Không thể kiểm tra trạng thái tài khoản')
          setSetup(false)
        }
      })
    return () => { active = false }
  }, [])

  async function onSubmit(e) {
    e.preventDefault()
    setError('')
    setLoading(true)
    try {
      if (setup) {
        const fields = e.currentTarget.elements
        const pin = fields.setupPin.value
        fields.setupPin.value = ''
        await tauriInvoke()('preview_setup', { pin })
        setUsername('admin')
        setPassword('123456')
        setSetup(false)
        await login('admin', '123456')
      } else {
        await login(username, password)
      }
      navigate('/')
    } catch (err) {
      setError(err?.message || (typeof err === 'string' ? err : 'Đăng nhập thất bại'))
    } finally {
      setLoading(false)
    }
  }

  async function openRestore() {
    setError('')
    try {
      setRestoreFolder(await tauriInvoke()('preview_first_restore_folder'))
    } catch (err) {
      setError(String(err))
    }
  }

  async function onRestore(event) {
    event.preventDefault()
    const form = event.currentTarget
    const filename = form.elements.archiveName.value.trim()
    const recoveryCode = form.elements.archiveCode.value.trim()
    const r2Credentials = restoreFromR2 ? {
      account: form.elements.r2Account.value.trim(),
      bucket: form.elements.r2Bucket.value.trim(),
      accessKeyId: form.elements.r2Access.value.trim(),
      secretAccessKey: form.elements.r2Secret.value.trim(),
    } : undefined
    form.elements.archiveCode.value = ''
    if (restoreFromR2) {
      form.elements.r2Access.value = ''
      form.elements.r2Secret.value = ''
    }
    setError('')
    setLoading(true)
    setRestoredProfile('')
    try {
      setRestoredProfile(await tauriInvoke()('preview_first_restore', { filename, recoveryCode, r2Credentials }))
    } catch (err) {
      setError(String(err))
    } finally {
      setLoading(false)
    }
  }

  async function onActivate() {
    setError('')
    setLoading(true)
    try {
      const id = restoredProfile.split(/[\\/]/).at(-1)
      await tauriInvoke()('preview_activate_first_restore', { id })
      setProfileSelected(true)
    } catch (err) {
      setError(String(err))
    } finally {
      setLoading(false)
    }
  }

  if (setup && restoreFolder) {
    return (
      <div className="auth-page">
        <form className="auth-card auth-card--setup" onSubmit={onRestore}>
          <div className="auth-card-body">
            <h1>Kiểm tra bản sao lưu</h1>
            <label className="auth-field">
              <span className="auth-label">Nguồn bản sao</span>
              <select
                value={restoreFromR2 ? 'r2' : 'local'}
                disabled={loading || profileSelected}
                onChange={(event) => {
                  setRestoreFromR2(event.target.value === 'r2')
                  setRestoredProfile('')
                  setError('')
                }}
              >
                <option value="local">Trên máy</option>
                <option value="r2">Cloudflare R2</option>
              </select>
            </label>
            {restoreFromR2 ? (
              <>
                <p>Dùng khóa có quyền đọc bucket. Ứng dụng không lưu khóa này.</p>
                <label className="auth-field">
                  <span className="auth-label">Account ID</span>
                  <input name="r2Account" required maxLength={32} pattern="[0-9A-Fa-f]{32}" />
                </label>
                <label className="auth-field">
                  <span className="auth-label">Bucket</span>
                  <input name="r2Bucket" required maxLength={63} />
                </label>
                <label className="auth-field">
                  <span className="auth-label">Access Key ID</span>
                  <input name="r2Access" required maxLength={128} autoComplete="off" />
                </label>
                <label className="auth-field">
                  <span className="auth-label">Secret Access Key</span>
                  <input name="r2Secret" type="password" required maxLength={128} autoComplete="new-password" />
                </label>
              </>
            ) : (
              <>
                <p>Chép file .psbak vào thư mục này rồi nhập tên file cùng mã khôi phục.</p>
                <input value={restoreFolder} readOnly aria-label="Thư mục sao lưu" />
              </>
            )}
            <label className="auth-field">
              <span className="auth-label">Tên file .psbak</span>
              <input name="archiveName" required maxLength={100} />
            </label>
            <label className="auth-field">
              <span className="auth-label">Mã khôi phục</span>
              <input name="archiveCode" type="password" required maxLength={115} autoComplete="off" />
            </label>
            {error && <p className="error" role="alert">{error}</p>}
            {restoredProfile && <p role="status">{profileSelected
              ? 'Đã chọn hồ sơ. Đóng và mở lại ứng dụng, rồi đăng nhập bằng tài khoản trong bản sao lưu.'
              : 'Đã xác minh bản sao. Có thể chọn hồ sơ này cho lần mở ứng dụng sau.'}</p>}
            {!profileSelected && (
              <>
                <button type="submit" className="auth-submit" disabled={loading}>{loading ? 'Đang xử lý…' : 'Kiểm tra và giải nén'}</button>
                {restoredProfile && <button type="button" disabled={loading} onClick={onActivate}>Dùng hồ sơ này khi mở lại</button>}
                <button type="button" className="ghost" disabled={loading} onClick={() => { setRestoreFolder(''); setRestoredProfile(''); setError('') }}>Quay lại</button>
              </>
            )}
          </div>
        </form>
      </div>
    )
  }

  return (
    <div className="auth-page">
      <form className={setup ? 'auth-card auth-card--setup' : 'auth-card'} onSubmit={onSubmit}>
        <div className="auth-card-hero" aria-hidden="true">
          <div className="auth-card-hero-photo" />
          <div className="auth-badge">
            <span className="auth-badge-title">Phúc Sơn</span>
            <span className="auth-badge-sub">Tạp hóa</span>
          </div>
        </div>

        <div className="auth-card-body">
          {setup && <h1>Tạo tài khoản đầu tiên</h1>}
          <label className="auth-field">
            <span className="auth-label">Tài khoản</span>
            <div className="auth-underline-wrap">
              <input
                value={setup ? 'admin' : username}
                readOnly={Boolean(setup)}
                onChange={(e) => setUsername(e.target.value)}
                autoComplete="username"
                placeholder="Nhập tài khoản"
              />
            </div>
          </label>

          <label className="auth-field">
            <span className="auth-label">Mật khẩu</span>
            <div className="auth-underline-wrap auth-password-row">
              <input
                type={showPassword ? 'text' : 'password'}
                value={setup ? '123456' : password}
                readOnly={Boolean(setup)}
                onChange={(e) => setPassword(e.target.value)}
                autoComplete="current-password"
                placeholder="Nhập mật khẩu"
              />
              <button
                type="button"
                className="auth-password-toggle"
                onClick={() => setShowPassword((v) => !v)}
                aria-label={showPassword ? 'Ẩn mật khẩu' : 'Hiện mật khẩu'}
                aria-pressed={showPassword}
                title={showPassword ? 'Ẩn mật khẩu' : 'Hiện mật khẩu'}
              >
                <EyeIcon open={showPassword} />
              </button>
            </div>
          </label>

          {setup && (
            <label className="auth-field">
              <span className="auth-label">PIN (4–8 chữ số)</span>
              <input name="setupPin" type="password" inputMode="numeric" pattern="[0-9]{4,8}" autoComplete="off" required />
            </label>
          )}

          {error && <p className="error">{error}</p>}

          <button type="submit" className="auth-submit" disabled={loading || setup === null}>
            {setup === null ? 'Đang kiểm tra…' : loading ? 'Đang xử lý…' : setup ? 'Tạo tài khoản' : 'Đăng nhập'}
          </button>
          {setup && <button type="button" className="ghost" onClick={openRestore} disabled={loading}>Tôi có bản sao lưu</button>}
        </div>
      </form>
    </div>
  )
}
