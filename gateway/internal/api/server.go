package api

import (
	"crypto/subtle"
	"encoding/json"
	"io"
	"net/http"
	"strings"

	"github.com/TaskNexus/tasknexus-plugin-lark/gateway/internal/manager"
	"github.com/TaskNexus/tasknexus-plugin-lark/gateway/internal/model"
)

func writeJSON(writer http.ResponseWriter, statusCode int, payload any) {
	writer.Header().Set("Content-Type", "application/json; charset=utf-8")
	writer.WriteHeader(statusCode)
	_ = json.NewEncoder(writer).Encode(payload)
}

func isAuthorized(request *http.Request, expectedToken string) bool {
	if expectedToken == "" {
		return false
	}
	header := strings.TrimSpace(request.Header.Get("Authorization"))
	if !strings.HasPrefix(header, "Bearer ") {
		return false
	}
	candidate := strings.TrimSpace(strings.TrimPrefix(header, "Bearer "))
	return subtle.ConstantTimeCompare([]byte(candidate), []byte(expectedToken)) == 1
}

func NewHandler(token string, sessionManager *manager.Manager) http.Handler {
	mux := http.NewServeMux()

	mux.HandleFunc("/health", func(writer http.ResponseWriter, request *http.Request) {
		if request.Method != http.MethodGet {
			writeJSON(writer, http.StatusMethodNotAllowed, map[string]string{"detail": "仅支持 GET 请求。"})
			return
		}
		writeJSON(writer, http.StatusOK, map[string]bool{"ok": true})
	})

	mux.HandleFunc("/internal/apps", func(writer http.ResponseWriter, request *http.Request) {
		if request.Method != http.MethodPut {
			writeJSON(writer, http.StatusMethodNotAllowed, map[string]string{"detail": "仅支持 PUT 请求。"})
			return
		}
		if !isAuthorized(request, token) {
			writeJSON(writer, http.StatusUnauthorized, map[string]string{"detail": "网关鉴权令牌无效。"})
			return
		}
		body, err := io.ReadAll(io.LimitReader(request.Body, 4*1024*1024))
		if err != nil {
			writeJSON(writer, http.StatusBadRequest, map[string]string{"detail": "读取应用同步请求体失败。"})
			return
		}
		var payload model.AppsSyncPayload
		if err := json.Unmarshal(body, &payload); err != nil {
			writeJSON(writer, http.StatusBadRequest, map[string]string{"detail": "应用同步载荷不是合法 JSON 对象。"})
			return
		}
		synced := sessionManager.ApplyApps(payload)
		writeJSON(writer, http.StatusOK, map[string]int{"synced": synced})
	})

	mux.HandleFunc("/internal/status", func(writer http.ResponseWriter, request *http.Request) {
		if request.Method != http.MethodGet {
			writeJSON(writer, http.StatusMethodNotAllowed, map[string]string{"detail": "仅支持 GET 请求。"})
			return
		}
		if !isAuthorized(request, token) {
			writeJSON(writer, http.StatusUnauthorized, map[string]string{"detail": "网关鉴权令牌无效。"})
			return
		}
		writeJSON(writer, http.StatusOK, sessionManager.Status())
	})

	return mux
}
