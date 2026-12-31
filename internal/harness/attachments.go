package harness

import (
	"encoding/json/jsontext"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"syscall"
	"time"

	"github.com/VBenevides/spore/internal/cleanup"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/sandbox"
)

// SESSION_IMAGE_PREFIX marks a session-owned image reference.
const SessionImagePrefix = "spore-session://"

const (
	maxSessionID = 80
	maxImageName = 128
	// SessionImageRetention is how long session images are kept.
	SessionImageRetention = 3 * 24 * time.Hour
	// MaxSessionImageBytes is the retained session image budget.
	MaxSessionImageBytes = 256 * 1024 * 1024
	// MaxAttachmentCacheBytes is the decoded cache budget.
	MaxAttachmentCacheBytes = 32 * 1024 * 1024
	imageCleanupStampFile   = "image-cleanup-stamps.json"
	imageCleanupStampLimit  = 4 * 1024 * 1024
)

func mediaTypeFor(path string) (string, bool) {
	base := filepath.Base(path)
	index := strings.LastIndexByte(base, '.')
	if index <= 0 || index == len(base)-1 {
		return "", false
	}
	switch strings.ToLower(base[index+1:]) {
	case "png":
		return models.ImageMediaTypes[0], true
	case "jpg", "jpeg":
		return models.ImageMediaTypes[1], true
	case "webp":
		return models.ImageMediaTypes[2], true
	}
	return "", false
}

func validSessionID(id string) bool {
	if id == "" || len(id) > maxSessionID {
		return false
	}
	for i := 0; i < len(id); i++ {
		b := id[i]
		alphanumeric := b >= 'a' && b <= 'z' || b >= 'A' && b <= 'Z' || b >= '0' && b <= '9'
		if !alphanumeric && b != '-' && b != '_' {
			return false
		}
	}
	return true
}

func validImageName(name string) bool {
	if name == "" || len(name) > maxImageName || strings.HasPrefix(name, ".") || name == "." || name == ".." {
		return false
	}
	for i := 0; i < len(name); i++ {
		b := name[i]
		alphanumeric := b >= 'a' && b <= 'z' || b >= 'A' && b <= 'Z' || b >= '0' && b <= '9'
		if !alphanumeric && b != '-' && b != '_' && b != '.' {
			return false
		}
	}
	_, ok := mediaTypeFor(name)
	return ok
}

func modelInvalid(message string) error { return errors.New("invalid model request: " + message) }

func parseSessionLabel(requested string) (string, string, error) {
	rest, found := strings.CutPrefix(requested, SessionImagePrefix)
	if !found {
		return "", "", modelInvalid("attachment is not a session image")
	}
	session, name, hasSlash := strings.Cut(rest, "/")
	if !hasSlash {
		return "", "", modelInvalid("session image label is malformed")
	}
	if !validSessionID(session) {
		return "", "", modelInvalid("session image label has an invalid session")
	}
	if !validImageName(name) {
		return "", "", modelInvalid("session image label has an invalid file name")
	}
	return session, name, nil
}

func sessionImagePath(images, session, requested string) (string, error) {
	labelSession, name, err := parseSessionLabel(requested)
	if err != nil {
		return "", err
	}
	if !validSessionID(session) {
		return "", modelInvalid("current session identifier is invalid")
	}
	if labelSession != session {
		return "", modelInvalid("session image belongs to another session")
	}
	return filepath.Join(images, name), nil
}

func privateDirectory(path string) error {
	metadata, err := os.Lstat(path)
	if err != nil {
		return modelInvalid("session image directory is not readable")
	}
	if !metadata.IsDir() {
		return modelInvalid("session image path is not a real directory")
	}
	if metadata.Mode().Perm()&0o077 != 0 {
		return modelInvalid("session image directory must be owner-only")
	}
	return nil
}

func sessionImageFile(images, session, requested string) (string, string, error) {
	path, err := sessionImagePath(images, session, requested)
	if err != nil {
		return "", "", err
	}
	if parent := filepath.Dir(images); parent != images {
		if err := privateDirectory(parent); err != nil {
			return "", "", err
		}
	}
	if err := privateDirectory(images); err != nil {
		return "", "", err
	}
	mediaType, ok := mediaTypeFor(path)
	if !ok {
		return "", "", modelInvalid("session image has an unsupported extension")
	}
	metadata, err := os.Lstat(path)
	if err != nil {
		return "", "", modelInvalid("session image is not a readable regular file")
	}
	if !metadata.Mode().IsRegular() || metadata.Size() > models.MaxImageBytes {
		return "", "", modelInvalid("session image must be a regular file within the size limit")
	}
	return path, mediaType, nil
}

func validateSessionImage(images, session, requested string) error {
	_, _, err := sessionImageFile(images, session, requested)
	return err
}

type imageStamp struct {
	device, inode, changed uint64
	length                 int64
	modified               time.Time
	hasModified            bool
}

func sessionImageStamp(images, session, requested string) (imageStamp, error) {
	path, _, err := sessionImageFile(images, session, requested)
	if err != nil {
		return imageStamp{}, err
	}
	metadata, err := os.Lstat(path)
	if err != nil {
		return imageStamp{}, modelInvalid("session image could not be read")
	}
	stamp := imageStamp{length: metadata.Size()}
	if info, ok := metadata.Sys().(*syscall.Stat_t); ok {
		stamp.device = uint64(info.Dev)
		stamp.inode = uint64(info.Ino)
		stamp.changed = uint64(info.Ctim.Sec)*1_000_000_000 + uint64(info.Ctim.Nsec)
	}
	if mod := metadata.ModTime(); !mod.IsZero() {
		stamp.modified, stamp.hasModified = mod, true
	}
	return stamp, nil
}

func sessionImageBytes(images, session, requested string) (string, []byte, error) {
	path, mediaType, err := sessionImageFile(images, session, requested)
	if err != nil {
		return "", nil, err
	}
	file, err := os.OpenFile(path, os.O_RDONLY|syscall.O_NOFOLLOW, 0)
	if err != nil {
		return "", nil, modelInvalid("session image could not be read")
	}
	defer cleanup.Close(file)
	metadata, err := file.Stat()
	if err != nil {
		return "", nil, modelInvalid("session image could not be read")
	}
	if !metadata.Mode().IsRegular() || metadata.Size() > models.MaxImageBytes {
		return "", nil, modelInvalid("session image must be a regular file within the size limit")
	}
	data, err := io.ReadAll(io.LimitReader(file, models.MaxImageBytes+1))
	if err != nil {
		return "", nil, modelInvalid("session image could not be read")
	}
	if len(data) > models.MaxImageBytes {
		return "", nil, modelInvalid("session image exceeds the size limit")
	}
	return mediaType, data, nil
}

// decodeModelMessage reads the Message shape that journals store. Unknown
// members are accepted, matching serde derive on the Rust side.
func decodeModelMessage(value []byte) (models.Message, error) {
	var message models.Message
	if err := protocol.Decode(value, &message); err != nil {
		return models.Message{}, err
	}
	return message, nil
}

type attachmentCacheEntry struct {
	metadata os.FileInfo
	length   int64
	modified time.Time
	part     models.ImagePart
	weight   int
	used     uint64
}

// AttachmentCache reuses decoded attachments while the file is unchanged.
type AttachmentCache struct {
	entries map[string]attachmentCacheEntry
	bytes   int
	clock   uint64
}

// NewAttachmentCache returns an empty cache.
func NewAttachmentCache() *AttachmentCache {
	return &AttachmentCache{entries: map[string]attachmentCacheEntry{}}
}

// BytesUsed returns the bytes retained by decoded attachments.
func (c *AttachmentCache) BytesUsed() int { return c.bytes }

// Len returns the number of cached entries.
func (c *AttachmentCache) Len() int { return len(c.entries) }

// IsEmpty reports that no entry is cached.
func (c *AttachmentCache) IsEmpty() bool { return len(c.entries) == 0 }

func (c *AttachmentCache) nextClock() uint64 {
	c.clock++
	return c.clock
}

// Load reads one attachment and reuses its prior decode when unchanged.
func (c *AttachmentCache) Load(config *Config, session, requested string) (models.ImagePart, error) {
	if c.entries == nil {
		c.entries = map[string]attachmentCacheEntry{}
	}
	path, err := resolveAttachment(config, session, requested)
	if err != nil {
		return models.ImagePart{}, err
	}
	metadata, err := os.Lstat(path)
	if err != nil {
		return models.ImagePart{}, modelInvalid("attachment is not a readable regular file")
	}
	if !metadata.Mode().IsRegular() || metadata.Size() > models.MaxImageBytes {
		return models.ImagePart{}, modelInvalid("attachment must be a regular file within the size limit")
	}
	if strings.HasPrefix(requested, SessionImagePrefix) {
		if err := validateSessionImage(filepath.Join(config.SessionsDir(), session, "images"), session, requested); err != nil {
			return models.ImagePart{}, err
		}
	}
	key := path + "\x00" + config.Workspace + "\x00" + requested
	length := metadata.Size()
	modified := metadata.ModTime()
	if cached, ok := c.entries[key]; ok && cached.length == length && cached.modified.Equal(modified) && sameAttachmentFile(cached.metadata, metadata) {
		part := cached.part
		used := c.nextClock()
		cached.used = used
		c.entries[key] = cached
		return cloneAttachmentPart(part), nil
	}
	part, err := LoadAttachment(config, session, requested)
	if err != nil {
		return models.ImagePart{}, err
	}
	weight := len(part.Data) + len(part.MediaType) + len(key) + 256
	if part.Source != nil {
		weight += len(*part.Source)
	}
	if old, ok := c.entries[key]; ok {
		c.bytes -= old.weight
		if c.bytes < 0 {
			c.bytes = 0
		}
		delete(c.entries, key)
	}
	if weight <= MaxAttachmentCacheBytes {
		for c.bytes+weight > MaxAttachmentCacheBytes {
			oldest := ""
			first := true
			var oldestKey attachmentCacheEntry
			for key, entry := range c.entries {
				if first || entry.used < oldestKey.used || entry.used == oldestKey.used && key < oldest {
					oldest, oldestKey, first = key, entry, false
				}
			}
			if oldest == "" {
				break
			}
			delete(c.entries, oldest)
			c.bytes -= oldestKey.weight
			if c.bytes < 0 {
				c.bytes = 0
			}
		}
		used := c.nextClock()
		c.bytes += weight
		c.entries[key] = attachmentCacheEntry{metadata: metadata, length: length, modified: modified, part: cloneAttachmentPart(part), weight: weight, used: used}
	}
	return part, nil
}

func cloneAttachmentPart(part models.ImagePart) models.ImagePart {
	if part.Source != nil {
		value := *part.Source
		part.Source = &value
	}
	return part
}

func sameAttachmentFile(old, current os.FileInfo) bool {
	if old == nil || !os.SameFile(old, current) {
		return false
	}
	previous, previousOK := old.Sys().(*syscall.Stat_t)
	now, nowOK := current.Sys().(*syscall.Stat_t)
	return previousOK && nowOK && previous.Ctim == now.Ctim
}

// Clear clears every cached entry.
func (c *AttachmentCache) Clear() {
	c.entries = map[string]attachmentCacheEntry{}
	c.bytes = 0
	c.clock = 0
}

func resolveAttachment(config *Config, session, requested string) (string, error) {
	if strings.HasPrefix(requested, SessionImagePrefix) {
		return sessionImagePath(filepath.Join(config.SessionsDir(), session, "images"), session, requested)
	}
	profile := &sandbox.Profile{
		Workspace: config.Workspace, ReadOnlyRoots: config.ReadOnlyRoots,
	}
	path, err := sandbox.ResolvePath(profile, requested, false)
	if err != nil {
		return "", modelInvalid("attachment path is denied: " + err.Error())
	}
	return path, nil
}

// LoadAttachment reads one attachment with the path and image rules.
func LoadAttachment(config *Config, session, requested string) (models.ImagePart, error) {
	if requested == "" || strings.TrimSpace(requested) != requested || strings.ContainsRune(requested, 0) {
		return models.ImagePart{}, modelInvalid("attachment path is invalid; remove surrounding whitespace")
	}
	if strings.HasPrefix(requested, SessionImagePrefix) {
		images := filepath.Join(config.SessionsDir(), session, "images")
		mediaType, data, err := sessionImageBytes(images, session, requested)
		if err != nil {
			return models.ImagePart{}, err
		}
		source := requested
		return models.NewImagePart(mediaType, data, &source)
	}
	path, err := resolveAttachment(config, session, requested)
	if err != nil {
		return models.ImagePart{}, err
	}
	mediaType, ok := mediaTypeFor(path)
	if !ok {
		return models.ImagePart{}, modelInvalid("attachment must be a .png, .jpg, .jpeg, or .webp file")
	}
	metadata, err := os.Lstat(path)
	if err != nil {
		return models.ImagePart{}, modelInvalid("attachment is not a readable regular file")
	}
	if !metadata.Mode().IsRegular() || metadata.Size() > models.MaxImageBytes {
		return models.ImagePart{}, modelInvalid("attachment must be a regular file within the size limit")
	}
	file, err := os.OpenFile(path, os.O_RDONLY|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0)
	if err != nil {
		return models.ImagePart{}, modelInvalid("attachment could not be read")
	}
	defer cleanup.Close(file)
	opened, err := file.Stat()
	if err != nil || !opened.Mode().IsRegular() || !os.SameFile(metadata, opened) {
		return models.ImagePart{}, modelInvalid("attachment must be a regular file within the size limit")
	}
	actual, err := os.Readlink(fmt.Sprintf("/proc/self/fd/%d", file.Fd()))
	if err != nil {
		return models.ImagePart{}, modelInvalid("attachment could not be read")
	}
	if _, err := resolveAttachment(config, session, actual); err != nil {
		return models.ImagePart{}, err
	}
	data, err := io.ReadAll(io.LimitReader(file, models.MaxImageBytes+1))
	if err != nil {
		return models.ImagePart{}, modelInvalid("attachment could not be read")
	}
	if len(data) > models.MaxImageBytes {
		return models.ImagePart{}, modelInvalid("attachment exceeds the size limit")
	}
	label := ""
	relative, ok := stripAttachmentWorkspace(config.Workspace, path)
	if ok {
		label = strings.ReplaceAll(relative, "\\", "/")
	} else {
		label = filepath.Base(path)
		if label == "" || label == "." || label == "/" {
			label = "attachment"
		}
	}
	return models.NewImagePart(mediaType, data, &label)
}

func stripAttachmentWorkspace(workspace, path string) (string, bool) {
	if !policy.HasPathPrefix(path, workspace) {
		return "", false
	}
	trimmed := strings.TrimPrefix(path, strings.TrimRight(workspace, "/"))
	trimmed = strings.TrimPrefix(trimmed, "/")
	if trimmed == "" || strings.HasPrefix(trimmed, "../") {
		return "", false
	}
	return trimmed, true
}

// LoadAll reads one bounded attachment set.
func LoadAllAttachments(config *Config, session string, requested []string) ([]models.ImagePart, error) {
	if len(requested) > models.MaxImagesPerMessage {
		return nil, modelInvalid("too many attachments for one message")
	}
	parts := []models.ImagePart{}
	total := 0
	for _, path := range requested {
		duplicate := false
		for _, part := range parts {
			if part.Source != nil && *part.Source == path {
				duplicate = true
				break
			}
		}
		if duplicate {
			continue
		}
		part, err := LoadAttachment(config, session, path)
		if err != nil {
			return nil, err
		}
		data, err := part.Bytes()
		if err != nil {
			return nil, err
		}
		total += len(data)
		if total > models.MaxTotalImageBytes {
			return nil, modelInvalid("attachments exceed the total size limit")
		}
		parts = append(parts, part)
	}
	return parts, nil
}

func imageDirectories(sessions string) []string {
	entries, err := os.ReadDir(sessions)
	if err != nil {
		return []string{}
	}
	result := []string{}
	for _, entry := range entries {
		if !entry.IsDir() {
			continue
		}
		images := filepath.Join(sessions, entry.Name(), "images")
		info, err := os.Lstat(images)
		if err != nil || !info.IsDir() {
			continue
		}
		result = append(result, images)
	}
	return result
}

type imageFile struct {
	path     string
	length   uint64
	modified *time.Time
}

func imageFiles(images string) []imageFile {
	entries, err := os.ReadDir(images)
	if err != nil {
		return []imageFile{}
	}
	result := []imageFile{}
	for _, entry := range entries {
		path := filepath.Join(images, entry.Name())
		if _, ok := mediaTypeFor(path); !ok {
			continue
		}
		info, err := os.Lstat(path)
		if err != nil || !info.Mode().IsRegular() {
			continue
		}
		modified := info.ModTime()
		result = append(result, imageFile{path: path, length: uint64(info.Size()), modified: &modified})
	}
	return result
}

func removeEmptyDirectory(path string) { _ = os.Remove(path) }

type imageDirStamp struct {
	Len           uint64 `json:"len"`
	Modified      uint64 `json:"modified"`
	ModifiedNanos uint32 `json:"modified_nanos"`
	Changed       uint64 `json:"changed"`
	ChangedNanos  uint32 `json:"changed_nanos"`
	Inode         uint64 `json:"inode"`
}

type cachedImageFile struct {
	Path     string    `json:"path"`
	Len      uint64    `json:"len"`
	Modified [2]uint64 `json:"-"`
}

func (f cachedImageFile) MarshalJSON() ([]byte, error) {
	modified := any(nil)
	if f.Modified[0] != ^uint64(0) {
		modified = []any{f.Modified[0], f.Modified[1]}
	}
	return encodeJSON(struct {
		Path     string `json:"path"`
		Len      uint64 `json:"len"`
		Modified any    `json:"modified"`
	}{f.Path, f.Len, modified})
}

func (f *cachedImageFile) UnmarshalJSON(data []byte) error {
	var raw struct {
		Path     string         `json:"path"`
		Len      uint64         `json:"len"`
		Modified jsontext.Value `json:"modified"`
	}
	if err := decodeJSON(data, &raw); err != nil {
		return err
	}
	f.Path = raw.Path
	f.Len = raw.Len
	f.Modified = [2]uint64{^uint64(0), 0}
	if len(raw.Modified) != 0 && raw.Modified.Kind() == '[' {
		items, ok := parseArray(raw.Modified)
		if !ok || len(items) != 2 {
			return errors.New("invalid modified time")
		}
		sec, ok1 := valueUint(items[0])
		nano, ok2 := valueUint(items[1])
		if !ok1 || !ok2 || nano > 0xffffffff {
			return errors.New("invalid modified time")
		}
		f.Modified = [2]uint64{sec, nano}
	} else if len(raw.Modified) != 0 && raw.Modified.Kind() != 'n' {
		return errors.New("invalid modified time")
	}
	return nil
}

type imageDirCache struct {
	Directory imageDirStamp     `json:"directory"`
	Files     []cachedImageFile `json:"files"`
}

type imageCleanupStamps struct {
	Sessions map[string]imageDirCache `json:"sessions"`
}

func imageTimeParts(value *time.Time) ([2]uint64, bool) {
	if value == nil {
		return [2]uint64{}, false
	}
	seconds := value.Unix()
	if seconds < 0 {
		return [2]uint64{}, false
	}
	nanos := uint64(value.Nanosecond())
	return [2]uint64{uint64(seconds), nanos}, true
}

func imageTimeFromParts(parts [2]uint64) *time.Time {
	if parts[0] == ^uint64(0) {
		return nil
	}
	if parts[0] > uint64(^uint64(0)>>1) {
		return nil
	}
	value := time.Unix(int64(parts[0]), int64(parts[1]))
	return &value
}

func imageDirStampFor(path string) (imageDirStamp, bool) {
	info, err := os.Lstat(path)
	if err != nil || !info.Mode().IsDir() {
		return imageDirStamp{}, false
	}
	modified := info.ModTime()
	parts, ok := imageTimeParts(&modified)
	if !ok {
		return imageDirStamp{}, false
	}
	stamp := imageDirStamp{
		Len: uint64(info.Size()), Modified: parts[0], ModifiedNanos: uint32(parts[1]),
	}
	if raw, ok := info.Sys().(*syscall.Stat_t); ok {
		stamp.Changed = uint64(raw.Ctim.Sec)
		stamp.ChangedNanos = uint32(raw.Ctim.Nsec)
		stamp.Inode = uint64(raw.Ino)
	}
	return stamp, true
}

func cachedImageFileFor(path string, length uint64, modified *time.Time) cachedImageFile {
	parts, ok := imageTimeParts(modified)
	if !ok {
		parts = [2]uint64{^uint64(0), 0}
	}
	return cachedImageFile{Path: path, Len: length, Modified: parts}
}

func validCachedImage(file cachedImageFile, now time.Time) bool {
	modified := imageTimeFromParts(file.Modified)
	if expiredImage(modified, now) {
		return false
	}
	info, err := os.Lstat(file.Path)
	if err != nil {
		return false
	}
	if !info.Mode().IsRegular() || uint64(info.Size()) != file.Len {
		return false
	}
	current := info.ModTime()
	parts, ok := imageTimeParts(&current)
	if !ok || parts != file.Modified {
		return false
	}
	return true
}

func loadImageStamps(sessions string) imageCleanupStamps {
	stamps := imageCleanupStamps{Sessions: map[string]imageDirCache{}}
	stateDir := filepath.Dir(sessions)
	path := filepath.Join(stateDir, imageCleanupStampFile)
	info, err := os.Lstat(path)
	if err != nil || !info.Mode().IsRegular() || info.Size() > imageCleanupStampLimit {
		return stamps
	}
	data, err := os.ReadFile(path)
	if err != nil {
		return stamps
	}
	var parsed imageCleanupStamps
	if err := decodeJSON(data, &parsed); err != nil || parsed.Sessions == nil {
		return stamps
	}
	return parsed
}

func saveImageStamps(sessions string, stamps imageCleanupStamps) error {
	stateDir := filepath.Dir(sessions)
	file, err := os.CreateTemp(stateDir, ".image-stamps-")
	if err != nil {
		return err
	}
	name := file.Name()
	data, err := encodeJSON(stamps)
	if err == nil {
		_, err = file.Write(data)
	}
	if closeErr := file.Close(); err == nil {
		err = closeErr
	}
	if err != nil {
		_ = os.Remove(name)
		return err
	}
	if err := os.Rename(name, filepath.Join(stateDir, imageCleanupStampFile)); err != nil {
		_ = os.Remove(name)
		return err
	}
	return nil
}

func expiredImage(modified *time.Time, now time.Time) bool {
	if modified == nil {
		return false
	}
	if now.Before(*modified) {
		return false
	}
	return now.Sub(*modified) >= SessionImageRetention
}

func trimImageBudget(retained []imageFile) int {
	total := uint64(0)
	for _, file := range retained {
		total += file.length
	}
	if total <= MaxSessionImageBytes {
		return 0
	}
	sort.SliceStable(retained, func(i, j int) bool {
		left := time.Unix(0, 0)
		right := time.Unix(0, 0)
		if retained[i].modified != nil {
			left = *retained[i].modified
		}
		if retained[j].modified != nil {
			right = *retained[j].modified
		}
		return left.Before(right)
	})
	removed := 0
	for _, file := range retained {
		if total <= MaxSessionImageBytes {
			break
		}
		if err := os.Remove(file.path); err == nil {
			if total >= file.length {
				total -= file.length
			} else {
				total = 0
			}
			removed++
		}
	}
	return removed
}

func sessionOfImageDirectory(images string) string {
	return filepath.Base(filepath.Dir(images))
}

func prunableImageDirectories(sessions string) []string {
	result := []string{}
	stateDir := filepath.Dir(sessions)
	for _, images := range imageDirectories(sessions) {
		id := sessionOfImageDirectory(images)
		if trashContains(stateDir, id) {
			continue
		}
		result = append(result, images)
	}
	return result
}

type imageScan struct {
	dirty    bool
	seen     map[string]bool
	removed  int
	retained []imageFile
	scanned  map[string]imageDirCache
}

func (s *imageScan) directory(images string, stamps *imageCleanupStamps, now time.Time) {
	id := sessionOfImageDirectory(images)
	s.seen[id] = true
	stamp, hasStamp := imageDirStampFor(images)
	if hasStamp {
		if cache, ok := stamps.Sessions[id]; ok && cache.Directory == stamp {
			reusable := true
			for _, file := range cache.Files {
				if filepath.Dir(file.Path) != images || !validCachedImage(file, now) {
					reusable = false
					break
				}
			}
			if reusable {
				for _, file := range cache.Files {
					s.retained = append(s.retained, imageFile{
						path: file.Path, length: file.Len, modified: imageTimeFromParts(file.Modified),
					})
				}
				return
			}
		}
	}
	before := len(s.retained)
	for _, file := range imageFiles(images) {
		if !expiredImage(file.modified, now) {
			s.retained = append(s.retained, file)
		} else if os.Remove(file.path) == nil {
			s.removed++
		}
	}
	removeEmptyDirectory(images)
	after, ok := imageDirStampFor(images)
	if !ok {
		if _, exists := stamps.Sessions[id]; exists {
			delete(stamps.Sessions, id)
			s.dirty = true
		}
		return
	}
	files := []cachedImageFile{}
	for _, file := range s.retained[before:] {
		files = append(files, cachedImageFileFor(file.path, file.length, file.modified))
	}
	s.scanned[id] = imageDirCache{Directory: after, Files: files}
}

// PruneSessionImages removes expired and excess session images.
func PruneSessionImages(sessions string) int {
	now := time.Now()
	directories := prunableImageDirectories(sessions)
	stamps := loadImageStamps(sessions)
	if stamps.Sessions == nil {
		stamps.Sessions = map[string]imageDirCache{}
	}
	scan := imageScan{seen: map[string]bool{}, scanned: map[string]imageDirCache{}}
	for _, images := range directories {
		scan.directory(images, &stamps, now)
	}
	trimmed := trimImageBudget(scan.retained)
	dirty := scan.dirty
	if trimmed > 0 {
		for _, images := range directories {
			removeEmptyDirectory(images)
		}
		if len(stamps.Sessions) > 0 {
			dirty = true
		}
		stamps.Sessions = map[string]imageDirCache{}
	} else {
		for id, cache := range scan.scanned {
			stamps.Sessions[id] = cache
			dirty = true
		}
	}
	before := len(stamps.Sessions)
	for id := range stamps.Sessions {
		if !scan.seen[id] {
			delete(stamps.Sessions, id)
		}
	}
	if len(stamps.Sessions) != before {
		dirty = true
	}
	if dirty {
		_ = saveImageStamps(sessions, stamps)
	}
	return scan.removed + trimmed
}
