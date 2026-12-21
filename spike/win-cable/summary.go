package main

import (
	"bufio"
	"errors"
	"flag"
	"fmt"
	"os"
	"strings"
)

type multiFlag []string

func (m *multiFlag) String() string     { return strings.Join(*m, ",") }
func (m *multiFlag) Set(s string) error { *m = append(*m, s); return nil }

// summary: the run's summary.md, a PASS/FAIL/INFO table from row files ("step RESULT detail"),
// with the header lines from -meta. -mask old=new replaces text that must not reach a public
// issue (the user's profile path, the computer's name, LAN addresses).
func cmdSummary(args []string) error {
	fs := flag.NewFlagSet("summary", flag.ExitOnError)
	out := fs.String("out", "", "summary.md to write")
	title := fs.String("title", "sekimore-vm spike: Windows vsock cable (Issue #2)", "")
	meta := fs.String("meta", "", "file of header lines (each becomes a list item)")
	notes := fs.String("notes", "", "markdown appended after the table (e.g. the command lines)")
	var rows, masks multiFlag
	fs.Var(&rows, "rows", "a row file (repeatable)")
	fs.Var(&masks, "mask", "old=new (repeatable)")
	fs.Parse(args)
	if *out == "" {
		return errors.New("summary: -out is required")
	}
	var b strings.Builder
	fmt.Fprintf(&b, "# %s\n\n", *title)
	if *meta != "" {
		if lines, err := readLines(*meta); err == nil {
			for _, l := range lines {
				if strings.TrimSpace(l) != "" {
					fmt.Fprintf(&b, "- %s\n", strings.TrimSpace(l))
				}
			}
			b.WriteString("\n")
		}
	}
	b.WriteString("| step | result | detail |\n|---|---|---|\n")
	count := map[string]int{}
	for _, rf := range rows {
		lines, err := readLines(rf)
		if err != nil {
			continue
		}
		for _, l := range lines {
			f := strings.SplitN(strings.TrimSpace(l), " ", 3)
			if len(f) < 2 {
				continue
			}
			d := ""
			if len(f) == 3 {
				d = f[2]
			}
			res := f[1]
			if res != "PASS" && res != "FAIL" && res != "INFO" {
				continue
			}
			count[res]++
			fmt.Fprintf(&b, "| %s | %s | %s |\n", f[0], res, strings.ReplaceAll(d, "|", "\\|"))
		}
	}
	fmt.Fprintf(&b, "\n**%d PASS, %d FAIL, %d INFO**\n", count["PASS"], count["FAIL"], count["INFO"])
	if *notes != "" {
		if lines, err := readLines(*notes); err == nil {
			b.WriteString("\n" + strings.Join(lines, "\n") + "\n")
		}
	}
	s := b.String()
	for _, m := range masks {
		if o, n, ok := strings.Cut(m, "="); ok && o != "" {
			s = strings.ReplaceAll(s, o, n)
		}
	}
	if err := os.WriteFile(*out, []byte(s), 0o644); err != nil {
		return err
	}
	fmt.Printf("SUMMARY: %d PASS, %d FAIL, %d INFO -- %s\n", count["PASS"], count["FAIL"], count["INFO"], *out)
	return nil
}

// readLines reads a text file, tolerating a UTF-8 BOM and CRLF (rows written by PowerShell).
func readLines(p string) ([]string, error) {
	f, err := os.Open(p)
	if err != nil {
		return nil, err
	}
	defer f.Close()
	var r []string
	sc := bufio.NewScanner(f)
	sc.Buffer(make([]byte, 1<<20), 1<<20)
	first := true
	for sc.Scan() {
		l := strings.TrimRight(sc.Text(), "\r")
		if first {
			l = strings.TrimPrefix(l, "\ufeff")
			first = false
		}
		r = append(r, l)
	}
	return r, sc.Err()
}
