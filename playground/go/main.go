package main

import (
	"fmt"
	"net/http"
)

func main() {
	http.HandleFunc("/", func(w http.ResponseWriter, _ *http.Request) {
		fmt.Fprintln(w, "Hello from Go")
	})
	fmt.Println("go listening on http://127.0.0.1:8081")
	http.ListenAndServe("127.0.0.1:8081", nil)
}
