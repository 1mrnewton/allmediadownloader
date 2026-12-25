// A small script of the kind the sandbox is for: it defines a function that
// rearranges a string by fixed steps. Written for this example.

var steps = {
    flip: function (list) {
        list.reverse();
    },
    trade: function (list, place) {
        var first = list[0];
        list[0] = list[place % list.length];
        list[place % list.length] = first;
    },
    cut: function (list, count) {
        list.splice(0, count);
    }
};

function scramble(text) {
    var list = text.split('');
    steps.trade(list, 5);
    steps.flip(list);
    steps.cut(list, 1);
    steps.trade(list, 12);
    return list.join('');
}
