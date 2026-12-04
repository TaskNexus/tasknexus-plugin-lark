import { useState } from 'react'
import { useTranslation } from 'react-i18next'
import { Button, errorMessage, toast } from '@tasknexus/plugin-sdk'
import { feishuApi } from '@/service/feishu'

function FeishuLogo() {
  return (
    <svg className="size-4" viewBox="0 0 24 24" fill="none" xmlns="http://www.w3.org/2000/svg">
      <path d="M4.5 4.5L11 8.5V15.5L4.5 11.5V4.5Z" fill="#00D6B9" />
      <path d="M11 8.5L19.5 4.5V11.5L11 15.5V8.5Z" fill="#3370FF" />
      <path d="M4.5 11.5L11 15.5V19.5L4.5 15.5V11.5Z" fill="#00D6B9" />
      <path d="M11 15.5L19.5 11.5V15.5L11 19.5V15.5Z" fill="#3370FF" />
    </svg>
  )
}

export function FeishuLoginButton() {
  const { t } = useTranslation('feishu')
  const [redirecting, setRedirecting] = useState(false)

  const handleClick = async () => {
    setRedirecting(true)
    try {
      const { authorize_url } = await feishuApi.loginUrl()
      window.location.href = authorize_url
    } catch (error) {
      setRedirecting(false)
      toast.error(errorMessage(error))
    }
  }

  return (
    <Button size="large" loading={redirecting} onClick={handleClick}>
      {!redirecting && <FeishuLogo />}
      {t('auth.loginButton')}
    </Button>
  )
}
