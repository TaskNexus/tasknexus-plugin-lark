package model

import "encoding/json"

type AppTarget struct {
	AppID     string `json:"app_id"`
	AppSecret string `json:"app_secret"`
	WSDomain  string `json:"ws_domain"`
	Domain    string `json:"domain"`
	Source    string `json:"source"`
	ProjectID *int   `json:"project_id,omitempty"`
}

type AppsSyncPayload struct {
	ConfigVersion string      `json:"config_version"`
	PrimaryAppID  string      `json:"primary_app_id"`
	IdleReason    string      `json:"idle_reason"`
	Apps          []AppTarget `json:"apps"`
}

type AppStatus struct {
	Connected      bool   `json:"connected"`
	Status         string `json:"status"`
	AppID          string `json:"app_id"`
	ConnectedAt    string `json:"connected_at"`
	LastHeartbeat  string `json:"last_heartbeat"`
	LastError      string `json:"last_error"`
	EventsReceived int64  `json:"events_received"`
}

type GatewayStatus struct {
	ConfigVersion string               `json:"config_version"`
	PrimaryAppID  string               `json:"primary_app_id"`
	IdleReason    string               `json:"idle_reason"`
	Apps          map[string]AppStatus `json:"apps"`
}

type EventForwardRequest struct {
	EventType string          `json:"event_type"`
	AppID     string          `json:"app_id"`
	Payload   json.RawMessage `json:"payload"`
}

type SessionWorkerConfig struct {
	App        AppTarget `json:"app"`
	BackendURL string    `json:"backend_url"`
	Token      string    `json:"token"`
}

type StatusUpdate struct {
	Kind      string `json:"kind"`
	Connected bool   `json:"connected"`
	Status    string `json:"status"`
	Message   string `json:"message"`
	Timestamp string `json:"timestamp"`
}
