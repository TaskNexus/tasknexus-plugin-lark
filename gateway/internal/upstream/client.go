package upstream

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"strings"
	"time"

	"github.com/TaskNexus/tasknexus-plugin-lark/gateway/internal/model"
)

type Client struct {
	backendURL     string
	token          string
	syncClient     *http.Client
	callbackClient *http.Client
	eventClient    *http.Client
}

func NewClient(backendURL string, token string) *Client {
	return &Client{
		backendURL: strings.TrimRight(strings.TrimSpace(backendURL), "/"),
		token:      strings.TrimSpace(token),
		syncClient: &http.Client{
			Timeout: 10 * time.Second,
		},
		callbackClient: &http.Client{
			Timeout: 2800 * time.Millisecond,
		},
		eventClient: &http.Client{
			Timeout: 10 * time.Second,
		},
	}
}

func (client *Client) FetchApps(ctx context.Context) (model.AppsSyncPayload, error) {
	endpoint := client.backendURL + "/api/feishu/internal/ws-apps/"
	request, err := http.NewRequestWithContext(ctx, http.MethodGet, endpoint, nil)
	if err != nil {
		return model.AppsSyncPayload{}, fmt.Errorf("构造拉取飞书应用列表请求失败: %w", err)
	}
	request.Header.Set("Authorization", "Bearer "+client.token)
	request.Header.Set("Accept", "application/json")

	response, err := client.syncClient.Do(request)
	if err != nil {
		return model.AppsSyncPayload{}, fmt.Errorf("拉取飞书应用列表失败: %w", err)
	}
	defer response.Body.Close()

	body, err := io.ReadAll(io.LimitReader(response.Body, 4*1024*1024))
	if err != nil {
		return model.AppsSyncPayload{}, fmt.Errorf("读取飞书应用列表响应失败: %w", err)
	}
	if response.StatusCode < 200 || response.StatusCode >= 300 {
		return model.AppsSyncPayload{}, fmt.Errorf("拉取飞书应用列表返回 HTTP %d: %s", response.StatusCode, strings.TrimSpace(string(body)))
	}

	var payload model.AppsSyncPayload
	if err := json.Unmarshal(body, &payload); err != nil {
		return model.AppsSyncPayload{}, fmt.Errorf("解析飞书应用列表响应失败: %w", err)
	}
	return payload, nil
}

func (client *Client) ForwardEvent(
	ctx context.Context,
	eventRequest model.EventForwardRequest,
	synchronous bool,
) (json.RawMessage, error) {
	rawBody, err := json.Marshal(eventRequest)
	if err != nil {
		return nil, fmt.Errorf("序列化飞书事件载荷失败: %w", err)
	}

	endpoint := client.backendURL + "/api/feishu/internal/ws-event/"
	request, err := http.NewRequestWithContext(ctx, http.MethodPost, endpoint, bytes.NewReader(rawBody))
	if err != nil {
		return nil, fmt.Errorf("构造飞书事件转发请求失败: %w", err)
	}
	request.Header.Set("Authorization", "Bearer "+client.token)
	request.Header.Set("Content-Type", "application/json; charset=utf-8")
	request.Header.Set("X-Feishu-App-Id", eventRequest.AppID)

	httpClient := client.eventClient
	if synchronous {
		httpClient = client.callbackClient
	}

	response, err := httpClient.Do(request)
	if err != nil {
		return nil, fmt.Errorf("转发飞书事件至后端失败: %w", err)
	}
	defer response.Body.Close()

	body, err := io.ReadAll(io.LimitReader(response.Body, 4*1024*1024))
	if err != nil {
		return nil, fmt.Errorf("读取飞书事件转发响应失败: %w", err)
	}
	if response.StatusCode < 200 || response.StatusCode >= 300 {
		return nil, fmt.Errorf("后端处理飞书事件返回 HTTP %d: %s", response.StatusCode, strings.TrimSpace(string(body)))
	}
	return json.RawMessage(bytes.TrimSpace(body)), nil
}
