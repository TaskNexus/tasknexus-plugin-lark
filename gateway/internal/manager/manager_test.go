package manager

import (
	"sync"
	"testing"

	"github.com/TaskNexus/tasknexus-plugin-lark/gateway/internal/model"
)

type fakeHandle struct {
	mu      sync.Mutex
	stopped bool
}

func (handle *fakeHandle) Stop() {
	handle.mu.Lock()
	defer handle.mu.Unlock()
	handle.stopped = true
}

func (handle *fakeHandle) isStopped() bool {
	handle.mu.Lock()
	defer handle.mu.Unlock()
	return handle.stopped
}

func TestManagerIncrementalSyncAndStatusUpdates(t *testing.T) {
	var startedApps []string
	handles := map[string][]*fakeHandle{}
	callbacks := map[string]func(model.StatusUpdate){}

	sessionManager := NewManager(func(target model.AppTarget, onUpdate func(model.StatusUpdate)) (SessionHandle, error) {
		handle := &fakeHandle{}
		startedApps = append(startedApps, target.AppID)
		handles[target.AppID] = append(handles[target.AppID], handle)
		callbacks[target.AppID] = onUpdate
		return handle, nil
	})

	synced := sessionManager.ApplyApps(model.AppsSyncPayload{
		ConfigVersion: "v1",
		PrimaryAppID:  "cli_a",
		Apps: []model.AppTarget{
			{AppID: "cli_a", AppSecret: "sec_a_1", Domain: "feishu", WSDomain: "https://open.feishu.cn"},
			{AppID: "cli_b", AppSecret: "sec_b_1", Domain: "lark", WSDomain: "https://open.larksuite.com"},
		},
	})
	if synced != 2 || len(startedApps) != 2 {
		t.Fatalf("期望启动 2 个会话，实际 synced=%d started=%v", synced, startedApps)
	}

	callbacks["cli_a"](model.StatusUpdate{Kind: "status", Connected: true, Status: "connected", Timestamp: "2026-12-25T02:00:00Z"})
	callbacks["cli_a"](model.StatusUpdate{Kind: "event", Timestamp: "2026-12-25T02:00:05Z"})

	status := sessionManager.Status()
	if !status.Apps["cli_a"].Connected || status.Apps["cli_a"].EventsReceived != 1 {
		t.Fatalf("应用状态更新异常: %+v", status.Apps["cli_a"])
	}

	synced = sessionManager.ApplyApps(model.AppsSyncPayload{
		ConfigVersion: "v2",
		PrimaryAppID:  "cli_a",
		Apps: []model.AppTarget{
			{AppID: "cli_a", AppSecret: "sec_a_1", Domain: "feishu", WSDomain: "https://open.feishu.cn"},
			{AppID: "cli_b", AppSecret: "sec_b_2", Domain: "lark", WSDomain: "https://open.larksuite.com"},
		},
	})
	if synced != 2 {
		t.Fatalf("期望同步 2 个会话，实际 %d", synced)
	}
	if handles["cli_a"][0].isStopped() {
		t.Fatalf("未变更的应用 cli_a 不应被重启")
	}
	if !handles["cli_b"][0].isStopped() || len(handles["cli_b"]) != 2 {
		t.Fatalf("密钥变更的应用 cli_b 应被停止并重建")
	}

	sessionManager.StopAll()
	if !handles["cli_a"][0].isStopped() || !handles["cli_b"][1].isStopped() {
		t.Fatalf("StopAll 应停止全部活跃会话")
	}
}
