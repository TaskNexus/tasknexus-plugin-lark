package main

import (
	"context"
	"encoding/json"
	"flag"
	"fmt"
	"io"
	"log"
	"net/http"
	"os"
	"os/signal"
	"strings"
	"sync"
	"syscall"
	"time"

	"github.com/TaskNexus/tasknexus-plugin-lark/gateway/internal/api"
	"github.com/TaskNexus/tasknexus-plugin-lark/gateway/internal/feishu"
	"github.com/TaskNexus/tasknexus-plugin-lark/gateway/internal/manager"
	"github.com/TaskNexus/tasknexus-plugin-lark/gateway/internal/model"
	"github.com/TaskNexus/tasknexus-plugin-lark/gateway/internal/upstream"
)

func runSessionWorkerMode() int {
	rawConfig, err := io.ReadAll(io.LimitReader(os.Stdin, 1024*1024))
	if err != nil {
		fmt.Fprintf(os.Stderr, "[feishu-gateway] 读取会话配置失败: %v\n", err)
		return 1
	}
	var workerConfig model.SessionWorkerConfig
	if err := json.Unmarshal(rawConfig, &workerConfig); err != nil {
		fmt.Fprintf(os.Stderr, "[feishu-gateway] 解析会话配置失败: %v\n", err)
		return 1
	}

	var writeMutex sync.Mutex
	encoder := json.NewEncoder(os.Stdout)
	emit := func(update model.StatusUpdate) {
		writeMutex.Lock()
		defer writeMutex.Unlock()
		_ = encoder.Encode(update)
	}

	ctx, stop := signal.NotifyContext(context.Background(), syscall.SIGTERM, syscall.SIGINT)
	defer stop()

	if err := feishu.RunSessionWorker(ctx, workerConfig, emit); err != nil && ctx.Err() == nil {
		fmt.Fprintf(os.Stderr, "[feishu-gateway] 会话运行异常退出: %v\n", err)
		return 1
	}
	return 0
}

func startSyncLoop(
	ctx context.Context,
	upstreamClient *upstream.Client,
	sessionManager *manager.Manager,
) {
	syncedOnce := false
	for {
		syncCtx, cancel := context.WithTimeout(ctx, 10*time.Second)
		payload, err := upstreamClient.FetchApps(syncCtx)
		cancel()
		if err != nil {
			log.Printf("[feishu-gateway] 向后端拉取飞书长连接应用列表失败: %v", err)
		} else {
			count := sessionManager.ApplyApps(payload)
			if !syncedOnce {
				log.Printf("[feishu-gateway] 初始同步完成，共加载 %d 个飞书长连接应用。", count)
				syncedOnce = true
			}
		}

		interval := 5 * time.Second
		if syncedOnce {
			interval = 60 * time.Second
		}
		select {
		case <-ctx.Done():
			return
		case <-time.After(interval):
		}
	}
}

func main() {
	sessionWorker := flag.Bool("session-worker", false, "以单应用长连接会话子进程模式运行")
	flag.Parse()

	if *sessionWorker {
		os.Exit(runSessionWorkerMode())
	}

	bindAddress := strings.TrimSpace(os.Getenv("FEISHU_GATEWAY_BIND"))
	if bindAddress == "" {
		bindAddress = "0.0.0.0:8790"
	}
	token := strings.TrimSpace(os.Getenv("FEISHU_GATEWAY_TOKEN"))
	if token == "" {
		fmt.Fprintln(os.Stderr, "[feishu-gateway] 缺少必需环境变量 FEISHU_GATEWAY_TOKEN。")
		os.Exit(1)
	}
	backendURL := strings.TrimSpace(os.Getenv("TASKNEXUS_BACKEND_URL"))
	if backendURL == "" {
		fmt.Fprintln(os.Stderr, "[feishu-gateway] 缺少必需环境变量 TASKNEXUS_BACKEND_URL。")
		os.Exit(1)
	}

	executablePath, err := os.Executable()
	if err != nil {
		fmt.Fprintf(os.Stderr, "[feishu-gateway] 获取当前可执行文件路径失败: %v\n", err)
		os.Exit(1)
	}

	sessionManager := manager.NewManager(
		manager.ProcessSessionStarter(executablePath, backendURL, token),
	)
	upstreamClient := upstream.NewClient(backendURL, token)

	ctx, stop := signal.NotifyContext(context.Background(), syscall.SIGTERM, syscall.SIGINT)
	defer stop()

	go startSyncLoop(ctx, upstreamClient, sessionManager)

	httpServer := &http.Server{
		Addr:              bindAddress,
		Handler:           api.NewHandler(token, sessionManager),
		ReadHeaderTimeout: 10 * time.Second,
	}

	go func() {
		<-ctx.Done()
		shutdownCtx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
		defer cancel()
		_ = httpServer.Shutdown(shutdownCtx)
		sessionManager.StopAll()
	}()

	log.Printf("[feishu-gateway] 托管网关启动监听 %s（后端回调地址 %s）", bindAddress, backendURL)
	if err := httpServer.ListenAndServe(); err != nil && err != http.ErrServerClosed {
		fmt.Fprintf(os.Stderr, "[feishu-gateway] HTTP 控制面监听异常: %v\n", err)
		sessionManager.StopAll()
		os.Exit(1)
	}
}
