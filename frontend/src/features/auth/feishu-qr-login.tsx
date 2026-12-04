import { useEffect, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { errorMessage, Spinner, toast } from '@tasknexus/plugin-sdk'
import { feishuApi } from '@/service/feishu'

declare global {
  interface Window {
    QRLogin?: (options: {
      id: string
      goto: string
      width: string
      height: string
      style?: string
    }) => unknown
  }
}

const SDK_URL =
  'https://lf-package-cn.feishucdn.com/obj/feishu-static/lark/passport/qrcode/LarkSSOSDKWebQRCode-1.0.3.js'
const CONTAINER_ID = 'feishu-qr-container'

let sdkLoading: Promise<void> | null = null

function loadFeishuQrSdk() {
  if (window.QRLogin) return Promise.resolve()
  if (!sdkLoading) {
    sdkLoading = new Promise<void>((resolve, reject) => {
      const script = document.createElement('script')
      script.src = SDK_URL
      script.onload = () => resolve()
      script.onerror = () => {
        sdkLoading = null
        reject(new Error('飞书扫码 SDK 加载失败'))
      }
      document.head.appendChild(script)
    })
  }
  return sdkLoading
}

function extractTmpCode(data: unknown) {
  if (typeof data === 'string' && data.length > 0) return data
  if (data && typeof data === 'object' && 'tmp_code' in data && data.tmp_code) {
    return String(data.tmp_code)
  }
  return null
}

export function FeishuQrLogin() {
  const { t } = useTranslation('feishu')
  const [loading, setLoading] = useState(true)
  const containerRef = useRef<HTMLDivElement>(null)
  const gotoUrlRef = useRef('')

  useEffect(() => {
    let cancelled = false
    Promise.all([loadFeishuQrSdk(), feishuApi.qrLoginUrl()]).then(
      ([, data]) => {
        if (cancelled) return
        gotoUrlRef.current = data.goto_url
        containerRef.current?.replaceChildren()
        window.QRLogin?.({
          id: CONTAINER_ID,
          goto: data.goto_url,
          width: '300',
          height: '300',
          style: 'border:none;background-color:#FFFFFF;',
        })
        setLoading(false)
      },
      (error) => {
        if (cancelled) return
        setLoading(false)
        toast.error(t('auth.qrFailed'), errorMessage(error))
      },
    )

    const handleMessage = (event: MessageEvent) => {
      if (!event.origin.includes('feishu.cn') && !event.origin.includes('larksuite.com')) return
      const tmpCode = extractTmpCode(event.data)
      if (!tmpCode) return
      window.location.href = `${gotoUrlRef.current}&tmp_code=${encodeURIComponent(tmpCode)}`
    }
    window.addEventListener('message', handleMessage)
    return () => {
      cancelled = true
      window.removeEventListener('message', handleMessage)
    }
  }, [t])

  return (
    <div className="flex flex-col items-center gap-4">
      <p className="text-text-secondary system-sm-regular">{t('auth.qrHint')}</p>
      <div className="relative size-[300px] overflow-hidden rounded-xl border-[0.5px] border-components-panel-border bg-white shadow-xs">
        <div id={CONTAINER_ID} ref={containerRef} className="size-full" />
        {loading && (
          <div className="absolute inset-0 flex items-center justify-center">
            <Spinner size={24} />
          </div>
        )}
      </div>
      <p className="text-text-tertiary system-xs-regular">{t('auth.qrConfirm')}</p>
    </div>
  )
}
