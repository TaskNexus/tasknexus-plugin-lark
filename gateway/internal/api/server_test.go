package api

import (
	"bytes"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"testing"

	"github.com/TaskNexus/tasknexus-plugin-lark/gateway/internal/manager"
	"github.com/TaskNexus/tasknexus-plugin-lark/gateway/internal/model"
)

type stubHandle struct{}

func (stubHandle) Stop() {}

func TestGatewayHTTPAPI(t *testing.T) {
	sessionManager := manager.NewManager(func(target model.AppTarget, onUpdate func(model.StatusUpdate)) (manager.SessionHandle, error) {
		onUpdate(model.StatusUpdate{
			Kind:      "status",
			Connected: true,
			Status:    "connected",
			Timestamp: "2026-12-25T02:00:00Z",
		})
		return stubHandle{}, nil
	})
	handler := NewHandler("secret-gateway-token", sessionManager)

	healthResponse := httptest.NewRecorder()
	handler.ServeHTTP(healthResponse, httptest.NewRequest(http.MethodGet, "/health", nil))
	if healthResponse.Code != http.StatusOK {
		t.Fatalf("期望 /health 返回 200，实际 %d", healthResponse.Code)
	}

	unauthorizedResponse := httptest.NewRecorder()
	handler.ServeHTTP(unauthorizedResponse, httptest.NewRequest(http.MethodGet, "/internal/status", nil))
	if unauthorizedResponse.Code != http.StatusUnauthorized {
		t.Fatalf("期望无令牌返回 401，实际 %d", unauthorizedResponse.Code)
	}

	syncBody := bytes.NewBufferString(`{"config_version":"v1","primary_app_id":"cli_demo","apps":[{"app_id":"cli_demo","app_secret":"sec_123","domain":"feishu","ws_domain":"https://open.feishu.cn"}]}`)
	syncRequest := httptest.NewRequest(http.MethodPut, "/internal/apps", syncBody)
	syncRequest.Header.Set("Authorization", "Bearer secret-gateway-token")
	syncResponse := httptest.NewRecorder()
	handler.ServeHTTP(syncResponse, syncRequest)
	if syncResponse.Code != http.StatusOK {
		t.Fatalf("期望 PUT /internal/apps 返回 200，实际 %d: %s", syncResponse.Code, syncResponse.Body.String())
	}

	statusRequest := httptest.NewRequest(http.MethodGet, "/internal/status", nil)
	statusRequest.Header.Set("Authorization", "Bearer secret-gateway-token")
	statusResponse := httptest.NewRecorder()
	handler.ServeHTTP(statusResponse, statusRequest)
	if statusResponse.Code != http.StatusOK {
		t.Fatalf("期望 GET /internal/status 返回 200，实际 %d", statusResponse.Code)
	}

	var statusPayload model.GatewayStatus
	if err := json.Unmarshal(statusResponse.Body.Bytes(), &statusPayload); err != nil {
		t.Fatalf("解析状态响应失败: %v", err)
	}
	if !statusPayload.Apps["cli_demo"].Connected {
		t.Fatalf("期望 cli_demo 已连接，实际 %+v", statusPayload.Apps["cli_demo"])
	}
}
