package manager

import (
	"bufio"
	"bytes"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"log"
	"os"
	"os/exec"
	"sync"
	"time"

	"github.com/TaskNexus/tasknexus-plugin-lark/gateway/internal/model"
)

type SessionHandle interface {
	Stop()
}

type SessionStarter func(target model.AppTarget, onUpdate func(model.StatusUpdate)) (SessionHandle, error)

type managedSession struct {
	target      model.AppTarget
	fingerprint string
	handle      SessionHandle
	status      model.AppStatus
}

type Manager struct {
	mu            sync.Mutex
	starter       SessionStarter
	sessions      map[string]*managedSession
	configVersion string
	primaryAppID  string
	idleReason    string
}

func NewManager(starter SessionStarter) *Manager {
	return &Manager{
		starter:  starter,
		sessions: make(map[string]*managedSession),
	}
}

func CredentialsFingerprint(target model.AppTarget) string {
	raw := target.Domain + "|" + target.WSDomain + "|" + target.AppID + "|" + target.AppSecret
	sum := sha256.Sum256([]byte(raw))
	return hex.EncodeToString(sum[:])
}

func (manager *Manager) ApplyApps(payload model.AppsSyncPayload) int {
	desired := make(map[string]model.AppTarget, len(payload.Apps))
	for _, target := range payload.Apps {
		if target.AppID == "" || target.AppSecret == "" {
			continue
		}
		desired[target.AppID] = target
	}

	var toStop []SessionHandle
	var toStart []struct {
		target      model.AppTarget
		fingerprint string
	}

	manager.mu.Lock()
	manager.configVersion = payload.ConfigVersion
	manager.primaryAppID = payload.PrimaryAppID
	manager.idleReason = payload.IdleReason

	for appID, existing := range manager.sessions {
		nextTarget, exists := desired[appID]
		if !exists || CredentialsFingerprint(nextTarget) != existing.fingerprint {
			toStop = append(toStop, existing.handle)
			delete(manager.sessions, appID)
		}
	}

	for appID, nextTarget := range desired {
		if _, exists := manager.sessions[appID]; exists {
			continue
		}
		toStart = append(toStart, struct {
			target      model.AppTarget
			fingerprint string
		}{
			target:      nextTarget,
			fingerprint: CredentialsFingerprint(nextTarget),
		})
	}
	manager.mu.Unlock()

	for _, handle := range toStop {
		handle.Stop()
	}

	for _, item := range toStart {
		target := item.target
		fingerprint := item.fingerprint
		nowText := time.Now().UTC().Format(time.RFC3339)

		manager.mu.Lock()
		manager.sessions[target.AppID] = &managedSession{
			target:      target,
			fingerprint: fingerprint,
			handle:      noopHandle{},
			status: model.AppStatus{
				Connected:     false,
				Status:        "connecting",
				AppID:         target.AppID,
				LastHeartbeat: nowText,
			},
		}
		manager.mu.Unlock()

		handle, err := manager.starter(target, func(update model.StatusUpdate) {
			manager.applyUpdate(target.AppID, fingerprint, update)
		})

		manager.mu.Lock()
		current, exists := manager.sessions[target.AppID]
		if !exists || current.fingerprint != fingerprint {
			manager.mu.Unlock()
			if err == nil && handle != nil {
				handle.Stop()
			}
			continue
		}
		if err != nil {
			current.status.Connected = false
			current.status.Status = "error"
			current.status.LastHeartbeat = time.Now().UTC().Format(time.RFC3339)
			current.status.LastError = err.Error()
			manager.mu.Unlock()
			continue
		}
		current.handle = handle
		manager.mu.Unlock()
	}

	return len(desired)
}

func (manager *Manager) applyUpdate(appID string, fingerprint string, update model.StatusUpdate) {
	manager.mu.Lock()
	defer manager.mu.Unlock()

	session, exists := manager.sessions[appID]
	if !exists || session.fingerprint != fingerprint {
		return
	}

	timestamp := update.Timestamp
	if timestamp == "" {
		timestamp = time.Now().UTC().Format(time.RFC3339)
	}

	switch update.Kind {
	case "event":
		session.status.EventsReceived++
		session.status.LastHeartbeat = timestamp
	case "heartbeat":
		session.status.Connected = true
		session.status.Status = "connected"
		session.status.LastHeartbeat = timestamp
		session.status.LastError = ""
		if session.status.ConnectedAt == "" {
			session.status.ConnectedAt = timestamp
		}
	default:
		session.status.Connected = update.Connected
		session.status.Status = update.Status
		session.status.LastHeartbeat = timestamp
		if update.Connected {
			if session.status.ConnectedAt == "" {
				session.status.ConnectedAt = timestamp
			}
			session.status.LastError = ""
		} else {
			session.status.ConnectedAt = ""
			session.status.LastError = update.Message
		}
	}
}

func (manager *Manager) Status() model.GatewayStatus {
	manager.mu.Lock()
	defer manager.mu.Unlock()

	apps := make(map[string]model.AppStatus, len(manager.sessions))
	for appID, session := range manager.sessions {
		apps[appID] = session.status
	}
	return model.GatewayStatus{
		ConfigVersion: manager.configVersion,
		PrimaryAppID:  manager.primaryAppID,
		IdleReason:    manager.idleReason,
		Apps:          apps,
	}
}

func (manager *Manager) StopAll() {
	manager.mu.Lock()
	handles := make([]SessionHandle, 0, len(manager.sessions))
	for appID, session := range manager.sessions {
		handles = append(handles, session.handle)
		delete(manager.sessions, appID)
	}
	manager.mu.Unlock()

	for _, handle := range handles {
		handle.Stop()
	}
}

type noopHandle struct{}

func (noopHandle) Stop() {}

type processSessionHandle struct {
	command *exec.Cmd
	once    sync.Once
	done    chan struct{}
}

func (handle *processSessionHandle) Stop() {
	handle.once.Do(func() {
		if handle.command.Process != nil {
			_ = handle.command.Process.Kill()
		}
		<-handle.done
	})
}

func ProcessSessionStarter(executablePath string, backendURL string, token string) SessionStarter {
	return func(target model.AppTarget, onUpdate func(model.StatusUpdate)) (SessionHandle, error) {
		workerConfig := model.SessionWorkerConfig{
			App:        target,
			BackendURL: backendURL,
			Token:      token,
		}
		encodedConfig, err := json.Marshal(workerConfig)
		if err != nil {
			return nil, fmt.Errorf("序列化飞书会话配置失败: %w", err)
		}

		command := exec.Command(executablePath, "--session-worker")
		command.Stdin = bytes.NewReader(encodedConfig)
		command.Stderr = os.Stderr

		stdoutPipe, err := command.StdoutPipe()
		if err != nil {
			return nil, fmt.Errorf("创建飞书会话输出管道失败: %w", err)
		}

		if err := command.Start(); err != nil {
			return nil, fmt.Errorf("启动飞书长连接会话子进程失败: %w", err)
		}

		done := make(chan struct{})
		go func() {
			defer close(done)
			scanner := bufio.NewScanner(stdoutPipe)
			scanner.Buffer(make([]byte, 0, 64*1024), 1024*1024)
			for scanner.Scan() {
				var update model.StatusUpdate
				if err := json.Unmarshal(scanner.Bytes(), &update); err == nil && update.Kind != "" {
					onUpdate(update)
				}
			}
			waitErr := command.Wait()
			if waitErr != nil {
				log.Printf("[feishu-gateway] 应用 %s 会话进程退出: %v", target.AppID, waitErr)
				onUpdate(model.StatusUpdate{
					Kind:      "status",
					Connected: false,
					Status:    "error",
					Message:   fmt.Sprintf("长连接会话进程异常退出: %v", waitErr),
					Timestamp: time.Now().UTC().Format(time.RFC3339),
				})
			}
		}()

		return &processSessionHandle{
			command: command,
			done:    done,
		}, nil
	}
}
