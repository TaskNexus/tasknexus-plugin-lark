package feishu

import (
	"context"
	"encoding/json"
	"fmt"
	"log"
	"strings"
	"time"

	larkcore "github.com/larksuite/oapi-sdk-go/v3/core"
	larkevent "github.com/larksuite/oapi-sdk-go/v3/event"
	"github.com/larksuite/oapi-sdk-go/v3/event/dispatcher"
	"github.com/larksuite/oapi-sdk-go/v3/event/dispatcher/callback"
	larkapplication "github.com/larksuite/oapi-sdk-go/v3/service/application/v6"
	larkapproval "github.com/larksuite/oapi-sdk-go/v3/service/approval/v4"
	larkim "github.com/larksuite/oapi-sdk-go/v3/service/im/v1"
	larkws "github.com/larksuite/oapi-sdk-go/v3/ws"

	"github.com/TaskNexus/tasknexus-plugin-lark/gateway/internal/model"
	"github.com/TaskNexus/tasknexus-plugin-lark/gateway/internal/upstream"
)

type EventForwarder interface {
	ForwardEvent(ctx context.Context, request model.EventForwardRequest, synchronous bool) (json.RawMessage, error)
}

type backendToastPayload struct {
	Type    string `json:"type"`
	Content string `json:"content"`
}

type backendCardPayload struct {
	Type string `json:"type"`
	Data any    `json:"data"`
}

type backendCardActionResponse struct {
	Toast *backendToastPayload `json:"toast"`
	Card  *backendCardPayload  `json:"card"`
}

type backendURLPreviewInlinePayload struct {
	Title string `json:"title"`
	URL   string `json:"url"`
}

type backendURLPreviewResponse struct {
	Inline *backendURLPreviewInlinePayload `json:"inline"`
	Card   *backendCardPayload             `json:"card"`
}

func DecodeCardActionResponse(raw json.RawMessage) *callback.CardActionTriggerResponse {
	response := &callback.CardActionTriggerResponse{}
	if len(raw) == 0 {
		return response
	}
	var decoded backendCardActionResponse
	if err := json.Unmarshal(raw, &decoded); err != nil {
		return response
	}
	if decoded.Toast != nil && decoded.Toast.Content != "" {
		toastType := decoded.Toast.Type
		if toastType == "" {
			toastType = "info"
		}
		response.Toast = &callback.Toast{
			Type:    toastType,
			Content: decoded.Toast.Content,
		}
	}
	if decoded.Card != nil && decoded.Card.Data != nil {
		cardType := decoded.Card.Type
		if cardType == "" {
			cardType = "raw"
		}
		response.Card = &callback.Card{
			Type: cardType,
			Data: decoded.Card.Data,
		}
	}
	return response
}

func DecodeURLPreviewResponse(raw json.RawMessage) *callback.URLPreviewGetResponse {
	response := &callback.URLPreviewGetResponse{}
	if len(raw) == 0 {
		return response
	}
	var decoded backendURLPreviewResponse
	if err := json.Unmarshal(raw, &decoded); err != nil {
		return response
	}
	if decoded.Inline != nil && decoded.Inline.Title != "" {
		inline := &callback.Inline{
			Title: decoded.Inline.Title,
		}
		if decoded.Inline.URL != "" {
			inline.URL = &callback.URL{
				CopyURL: decoded.Inline.URL,
			}
		}
		response.Inline = inline
	}
	if decoded.Card != nil && decoded.Card.Data != nil {
		cardType := decoded.Card.Type
		if cardType == "" {
			cardType = "raw"
		}
		response.Card = &callback.Card{
			Type: cardType,
			Data: decoded.Card.Data,
		}
	}
	return response
}

func BuildEventDispatcher(
	appID string,
	forwarder EventForwarder,
	emit func(model.StatusUpdate),
) *dispatcher.EventDispatcher {
	emitEventCount := func() {
		emit(model.StatusUpdate{
			Kind:      "event",
			Timestamp: time.Now().UTC().Format(time.RFC3339),
		})
	}

	forwardAsync := func(eventType string, rawBody []byte) {
		emitEventCount()
		payload := append([]byte(nil), rawBody...)
		go func() {
			ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
			defer cancel()
			_, err := forwarder.ForwardEvent(ctx, model.EventForwardRequest{
				EventType: eventType,
				AppID:     appID,
				Payload:   json.RawMessage(payload),
			}, false)
			if err != nil {
				log.Printf("[feishu-gateway] 转发异步事件 %s（app=%s）失败: %v", eventType, appID, err)
			}
		}()
	}

	return dispatcher.NewEventDispatcher("", "").
		OnP2CardActionTrigger(func(ctx context.Context, event *callback.CardActionTriggerEvent) (*callback.CardActionTriggerResponse, error) {
			emitEventCount()
			raw, err := forwarder.ForwardEvent(ctx, model.EventForwardRequest{
				EventType: "card.action.trigger",
				AppID:     appID,
				Payload:   json.RawMessage(event.Body),
			}, true)
			if err != nil {
				log.Printf("[feishu-gateway] 转发卡片回调（app=%s）失败: %v", appID, err)
				return &callback.CardActionTriggerResponse{
					Toast: &callback.Toast{
						Type:    "error",
						Content: "服务暂时不可用，请稍后重试",
					},
				}, nil
			}
			return DecodeCardActionResponse(raw), nil
		}).
		OnP2CardURLPreviewGet(func(ctx context.Context, event *callback.URLPreviewGetEvent) (*callback.URLPreviewGetResponse, error) {
			emitEventCount()
			raw, err := forwarder.ForwardEvent(ctx, model.EventForwardRequest{
				EventType: "url.preview.get",
				AppID:     appID,
				Payload:   json.RawMessage(event.Body),
			}, true)
			if err != nil {
				log.Printf("[feishu-gateway] 转发链接预览（app=%s）失败: %v", appID, err)
				return &callback.URLPreviewGetResponse{}, nil
			}
			return DecodeURLPreviewResponse(raw), nil
		}).
		OnP2MessageReceiveV1(func(ctx context.Context, event *larkim.P2MessageReceiveV1) error {
			forwardAsync("im.message.receive_v1", event.Body)
			return nil
		}).
		OnP2BotMenuV6(func(ctx context.Context, event *larkapplication.P2BotMenuV6) error {
			forwardAsync("application.bot.menu_v6", event.Body)
			return nil
		}).
		OnP2ChatAccessEventBotP2pChatEnteredV1(func(ctx context.Context, event *larkim.P2ChatAccessEventBotP2pChatEnteredV1) error {
			forwardAsync("im.chat.access_event.bot_p2p_chat_entered_v1", event.Body)
			return nil
		}).
		OnP2ChatMemberBotAddedV1(func(ctx context.Context, event *larkim.P2ChatMemberBotAddedV1) error {
			forwardAsync("im.chat.member.bot.added_v1", event.Body)
			return nil
		}).
		OnP2ChatMemberBotDeletedV1(func(ctx context.Context, event *larkim.P2ChatMemberBotDeletedV1) error {
			forwardAsync("im.chat.member.bot.deleted_v1", event.Body)
			return nil
		}).
		OnP2ApprovalUpdatedV4(func(ctx context.Context, event *larkapproval.P2ApprovalUpdatedV4) error {
			forwardAsync("approval.approval.updated_v4", event.Body)
			return nil
		}).
		OnCustomizedEvent("approval_instance", func(ctx context.Context, event *larkevent.EventReq) error {
			forwardAsync("approval_instance", event.Body)
			return nil
		}).
		OnCustomizedEvent("approval.instance.status_changed_v4", func(ctx context.Context, event *larkevent.EventReq) error {
			forwardAsync("approval.instance.status_changed_v4", event.Body)
			return nil
		})
}

type sessionLogger struct {
	appID string
	emit  func(model.StatusUpdate)
}

func (logger *sessionLogger) formatMessage(args []interface{}) string {
	return strings.TrimSpace(fmt.Sprint(args...))
}

func (logger *sessionLogger) Debug(_ context.Context, args ...interface{}) {
	message := logger.formatMessage(args)
	if strings.Contains(message, "ping success") {
		logger.emit(model.StatusUpdate{
			Kind:      "heartbeat",
			Connected: true,
			Status:    "connected",
			Timestamp: time.Now().UTC().Format(time.RFC3339),
		})
	}
}

func (logger *sessionLogger) Info(_ context.Context, args ...interface{}) {
	message := logger.formatMessage(args)
	log.Printf("[feishu-ws:%s] %s", logger.appID, message)
	if strings.Contains(message, "connected to ") {
		logger.emit(model.StatusUpdate{
			Kind:      "status",
			Connected: true,
			Status:    "connected",
			Timestamp: time.Now().UTC().Format(time.RFC3339),
		})
	}
}

func (logger *sessionLogger) Warn(_ context.Context, args ...interface{}) {
	message := logger.formatMessage(args)
	log.Printf("[feishu-ws:%s] WARN %s", logger.appID, message)
}

func (logger *sessionLogger) Error(_ context.Context, args ...interface{}) {
	message := logger.formatMessage(args)
	log.Printf("[feishu-ws:%s] ERROR %s", logger.appID, message)
	if strings.Contains(message, "connect failed") ||
		strings.Contains(message, "receive message failed") ||
		strings.Contains(message, "reconnect failed") ||
		strings.Contains(message, "connection is closed") {
		logger.emit(model.StatusUpdate{
			Kind:      "status",
			Connected: false,
			Status:    "error",
			Message:   message,
			Timestamp: time.Now().UTC().Format(time.RFC3339),
		})
	}
}

func RunSessionWorker(
	ctx context.Context,
	config model.SessionWorkerConfig,
	emit func(model.StatusUpdate),
) error {
	forwarder := upstream.NewClient(config.BackendURL, config.Token)
	eventHandler := BuildEventDispatcher(config.App.AppID, forwarder, emit)
	wsDomain := strings.TrimSpace(config.App.WSDomain)
	if wsDomain == "" {
		wsDomain = "https://open.feishu.cn"
	}

	wsLogger := &sessionLogger{
		appID: config.App.AppID,
		emit:  emit,
	}

	backoff := 5 * time.Second
	const maxBackoff = 60 * time.Second

	for {
		emit(model.StatusUpdate{
			Kind:      "status",
			Connected: false,
			Status:    "connecting",
			Timestamp: time.Now().UTC().Format(time.RFC3339),
		})

		wsClient := larkws.NewClient(
			config.App.AppID,
			config.App.AppSecret,
			larkws.WithEventHandler(eventHandler),
			larkws.WithDomain(wsDomain),
			larkws.WithLogger(wsLogger),
			larkws.WithLogLevel(larkcore.LogLevelDebug),
			larkws.WithAutoReconnect(true),
		)

		err := wsClient.Start(ctx)
		if ctx.Err() != nil {
			return ctx.Err()
		}
		if err != nil {
			emit(model.StatusUpdate{
				Kind:      "status",
				Connected: false,
				Status:    "error",
				Message:   err.Error(),
				Timestamp: time.Now().UTC().Format(time.RFC3339),
			})
		}

		select {
		case <-ctx.Done():
			return ctx.Err()
		case <-time.After(backoff):
		}
		backoff *= 2
		if backoff > maxBackoff {
			backoff = maxBackoff
		}
	}
}
