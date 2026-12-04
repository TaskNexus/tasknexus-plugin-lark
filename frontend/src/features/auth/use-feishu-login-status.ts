import { useQuery } from '@tanstack/react-query'
import { feishuApi, feishuKeys } from '@/service/feishu'

export function useFeishuLoginStatus() {
  const query = useQuery({
    queryKey: feishuKeys.loginStatus(),
    queryFn: feishuApi.loginStatus,
    staleTime: 60_000,
    retry: false,
  })
  return {
    enabled: Boolean(query.data?.login_enabled),
    loading: query.isLoading,
  }
}
