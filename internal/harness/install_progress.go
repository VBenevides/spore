package harness

import (
	"context"
	"time"
)

// installProgressInterval limits how often a download reports its bytes.
const installProgressInterval = 200 * time.Millisecond

// InstallProgress is one step of an extension installation. Done and Total are
// bytes. Total is zero when the step has no known size.
type InstallProgress struct {
	Stage       string
	Done, Total int64
}

type installProgressKey struct{}

// WithInstallProgress sends the steps of the installations under ctx to report.
func WithInstallProgress(ctx context.Context, report func(InstallProgress)) context.Context {
	return context.WithValue(ctx, installProgressKey{}, report)
}

// ReportInstallProgress passes a step to the listener of ctx, if there is one.
func ReportInstallProgress(ctx context.Context, progress InstallProgress) {
	if report, ok := ctx.Value(installProgressKey{}).(func(InstallProgress)); ok {
		report(progress)
	}
}

// downloadMeter counts the bytes of one download.
type downloadMeter struct {
	ctx      context.Context
	progress InstallProgress
	reported time.Time
}

func (m *downloadMeter) Write(p []byte) (int, error) {
	m.progress.Done += int64(len(p))
	if m.progress.Done == m.progress.Total || time.Since(m.reported) >= installProgressInterval {
		m.reported = time.Now()
		ReportInstallProgress(m.ctx, m.progress)
	}
	return len(p), nil
}
