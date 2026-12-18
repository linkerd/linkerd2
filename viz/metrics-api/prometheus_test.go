package api

import (
	"testing"

	"github.com/prometheus/common/model"
)

func TestGenerateLabelStringWithRegex(t *testing.T) {
	query := generateLabelStringWithRegex(model.LabelSet{}, "key", "value")
	if query != "{key=~\"^value.*\"}" {
		t.Errorf("Expected 'key=~\"^value.+\"', got '%s'", query)
	}
}

func TestGenerateLabelStringWithRegexQuotesTheValue(t *testing.T) {
	query := generateLabelStringWithRegex(model.LabelSet{}, "authority", `web" or (up) or request_total{x="`)
	expected := `{authority=~"^web\" or (up) or request_total{x=\".*"}`
	if query != expected {
		t.Errorf("Expected '%s', got '%s'", expected, query)
	}
}
