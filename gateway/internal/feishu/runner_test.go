package feishu

import (
	"context"
	"encoding/json"
	"testing"

	"github.com/larksuite/oapi-sdk-go/v3/event/dispatcher/callback"

	"github.com/TaskNexus/tasknexus-plugin-lark/gateway/internal/model"
)

type stubForwarder struct {
	requests    []model.EventForwardRequest
	synchronous []bool
	response    json.RawMessage
	err         error
}

func (forwarder *stubForwarder) ForwardEvent(
	_ context.Context,
	request model.EventForwardRequest,
	synchronous bool,
) (json.RawMessage, error) {
	forwarder.requests = append(forwarder.requests, request)
	forwarder.synchronous = append(forwarder.synchronous, synchronous)
	return forwarder.response, forwarder.err
}

func TestDecodeCardActionResponse(t *testing.T) {
	raw := json.RawMessage(`{
		"toast": {"type": "success", "content": "已批准放行"},
		"card": {"type": "raw", "data": {"schema": "2.0", "header": {"title": {"content": "ok"}}}}
	}`)
	decoded := DecodeCardActionResponse(raw)
	if decoded.Toast == nil || decoded.Toast.Type != "success" || decoded.Toast.Content != "已批准放行" {
		t.Fatalf("Toast 解码不符合预期: %+v", decoded.Toast)
	}
	if decoded.Card == nil || decoded.Card.Type != "raw" || decoded.Card.Data == nil {
		t.Fatalf("Card 解码不符合预期: %+v", decoded.Card)
	}
}

func TestDecodeURLPreviewResponse(t *testing.T) {
	raw := json.RawMessage(`{
		"inline": {"title": "[运行中] 任务 #42", "url": "https://wf.example.com/tasks/42"},
		"card": {"type": "raw", "data": {"schema": "2.0"}}
	}`)
	decoded := DecodeURLPreviewResponse(raw)
	if decoded.Inline == nil || decoded.Inline.Title != "[运行中] 任务 #42" {
		t.Fatalf("Inline 标题解码不符合预期: %+v", decoded.Inline)
	}
	if decoded.Inline.URL == nil || decoded.Inline.URL.CopyURL != "https://wf.example.com/tasks/42" {
		t.Fatalf("Inline URL 解码不符合预期: %+v", decoded.Inline.URL)
	}
	if decoded.Card == nil || decoded.Card.Type != "raw" || decoded.Card.Data == nil {
		t.Fatalf("Preview Card 解码不符合预期: %+v", decoded.Card)
	}
}

func TestBuildEventDispatcherRoutesCardCallback(t *testing.T) {
	forwarder := &stubForwarder{
		response: json.RawMessage(`{"toast":{"type":"success","content":"已处理"}}`),
	}
	eventCount := 0
	eventDispatcher := BuildEventDispatcher("cli_test_app", forwarder, func(update model.StatusUpdate) {
		if update.Kind == "event" {
			eventCount++
		}
	})

	rawPayload := []byte(`{"schema":"2.0","header":{"event_type":"card.action.trigger","app_id":"cli_test_app"},"event":{"operator":{"open_id":"ou_1"},"action":{"value":{"action_type":"feishu_manual_approval_gate"}}}}`)
	result, err := eventDispatcher.Do(context.Background(), rawPayload)
	if err != nil {
		t.Fatalf("分发 card.action.trigger 失败: %v", err)
	}
	cardResponse, ok := result.(*callback.CardActionTriggerResponse)
	if !ok || cardResponse.Toast == nil || cardResponse.Toast.Content != "已处理" {
		t.Fatalf("卡片回调返回值异常: %#v", result)
	}
	if len(forwarder.requests) != 1 || forwarder.requests[0].EventType != "card.action.trigger" {
		t.Fatalf("事件转发记录异常: %+v", forwarder.requests)
	}
	if !forwarder.synchronous[0] || eventCount != 1 {
		t.Fatalf("期望同步转发且计数为 1，实际 sync=%v count=%d", forwarder.synchronous, eventCount)
	}
}
