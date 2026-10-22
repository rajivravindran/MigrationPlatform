package connectors

import (
	"bufio"
	"context"
	"encoding/csv"
	"encoding/json"
	"encoding/xml"
	"errors"
	"fmt"
	"io"
)

// ScanRecord is one record seen by Scan. Record is the 1-based data record
// number (header excluded); Line is the 1-based physical line where the
// record starts when the format has one. Err is set when the record could
// not be parsed; Data is then nil.
type ScanRecord struct {
	Record int64
	Line   int64
	Data   map[string]any
	// Fields is the raw CSV field count (-1 for other formats).
	Fields int
	Err    error
	// Fatal: the parser cannot continue after Err; the scan ends.
	Fatal bool
}

// ScanVisitor receives every record. Returning an error stops the scan.
type ScanVisitor func(ScanRecord) error

// Scan streams a whole file source (csv, json, xml) for preflight. It parses
// with the same settings as the ingest connectors, so a record Scan accepts is
// a record a job reads, but it keeps going past recoverable CSV errors so all
// of them can be reported. header receives the CSV header row, if any.
func Scan(ctx context.Context, cfg Config, header func([]string), visit ScanVisitor) error {
	switch cfg.Kind {
	case "csv":
		return scanCSV(ctx, cfg, header, visit)
	case "json":
		return scanJSON(ctx, cfg, visit)
	case "xml":
		return scanXML(ctx, cfg, visit)
	default:
		return fmt.Errorf("%w: preflight scans csv, json and xml files, not %q", ErrUnsupportedKind, cfg.Kind)
	}
}

func scanCSV(ctx context.Context, cfg Config, header func([]string), visit ScanVisitor) error {
	src, err := openSource(ctx, cfg)
	if err != nil {
		return err
	}
	defer src.Close()
	delim := ','
	if s, ok := cfg.Config["delimiter"].(string); ok && len(s) == 1 {
		delim = rune(s[0])
	}
	r := csv.NewReader(bufio.NewReaderSize(src, 1<<20))
	r.Comma = delim
	r.FieldsPerRecord = -1

	var cols []string
	if hasHeader(cfg.Config) {
		rec, err := r.Read()
		if errors.Is(err, io.EOF) {
			header([]string{})
			return nil
		}
		if err != nil {
			// The connector fails to open such a file, so nothing is read.
			return visit(ScanRecord{Record: 0, Line: 1, Fields: -1, Err: fmt.Errorf("header: %w", err), Fatal: true})
		}
		cols = append(cols, rec...)
		header(cols)
	}
	var n int64
	for {
		if err := ctx.Err(); err != nil {
			return err
		}
		rec, err := r.Read()
		if errors.Is(err, io.EOF) {
			return nil
		}
		n++
		var pe *csv.ParseError
		if errors.As(err, &pe) {
			if verr := visit(ScanRecord{Record: n, Line: int64(pe.StartLine), Fields: -1, Err: err}); verr != nil {
				return verr
			}
			continue
		}
		if err != nil {
			return visit(ScanRecord{Record: n, Fields: -1, Err: err, Fatal: true})
		}
		line, _ := r.FieldPos(0)
		if verr := visit(ScanRecord{Record: n, Line: int64(line), Data: recordToMap(cols, rec), Fields: len(rec)}); verr != nil {
			return verr
		}
	}
}

func scanJSON(ctx context.Context, cfg Config, visit ScanVisitor) error {
	src, err := openSource(ctx, cfg)
	if err != nil {
		return err
	}
	defer src.Close()
	// Same two layouts as the connector: a top-level array, or JSON Lines.
	br := bufio.NewReader(src)
	first, err := firstNonSpace(br)
	if errors.Is(err, io.EOF) {
		return visit(ScanRecord{Fields: -1, Err: errors.New("json source is empty"), Fatal: true})
	}
	if err != nil {
		return visit(ScanRecord{Fields: -1, Err: err, Fatal: true})
	}
	dec := json.NewDecoder(br)
	array := first == '['
	switch {
	case array:
		if _, err := dec.Token(); err != nil {
			return visit(ScanRecord{Fields: -1, Err: err, Fatal: true})
		}
	case first != '{':
		return visit(ScanRecord{Fields: -1, Err: errors.New("json source must be a top-level array of records or JSON Lines (one object per line)"), Fatal: true})
	}
	var n int64
	for dec.More() {
		if err := ctx.Err(); err != nil {
			return err
		}
		n++
		var m map[string]any
		if err := dec.Decode(&m); err != nil {
			return visit(ScanRecord{Record: n, Fields: -1, Err: fmt.Errorf("%w (byte offset %d)", err, dec.InputOffset()), Fatal: true})
		}
		if verr := visit(ScanRecord{Record: n, Data: m, Fields: -1}); verr != nil {
			return verr
		}
	}
	if array {
		if _, err := dec.Token(); err != nil && !errors.Is(err, io.EOF) {
			return visit(ScanRecord{Record: n + 1, Fields: -1, Err: err, Fatal: true})
		}
	}
	return nil
}

func scanXML(ctx context.Context, cfg Config, visit ScanVisitor) error {
	src, err := openSource(ctx, cfg)
	if err != nil {
		return err
	}
	defer src.Close()
	tag, _ := cfg.Config["recordTag"].(string)
	if tag == "" {
		tag = "record"
	}
	dec := xml.NewDecoder(src)
	var n int64
	for {
		if err := ctx.Err(); err != nil {
			return err
		}
		tok, err := dec.Token()
		if errors.Is(err, io.EOF) {
			return nil
		}
		if err != nil {
			line, _ := dec.InputPos()
			return visit(ScanRecord{Record: n + 1, Line: int64(line), Fields: -1, Err: err, Fatal: true})
		}
		start, ok := tok.(xml.StartElement)
		if !ok || start.Name.Local != tag {
			continue
		}
		n++
		line, _ := dec.InputPos()
		m, err := decodeElement(dec, start)
		if err != nil {
			return visit(ScanRecord{Record: n, Line: int64(line), Fields: -1, Err: err, Fatal: true})
		}
		if verr := visit(ScanRecord{Record: n, Line: int64(line), Data: m, Fields: -1}); verr != nil {
			return verr
		}
	}
}
